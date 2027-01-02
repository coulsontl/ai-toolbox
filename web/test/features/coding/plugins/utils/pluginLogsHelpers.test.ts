/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type { PluginToolCallLogEntry } from '../../../../../services/pluginsApi.ts';
import {
  RUNTIME_LOG_TABLE_COLUMN_DEFS,
  SECURITY_AUDIT_TABLE_COLUMN_DEFS,
  TOOL_CALL_TABLE_COLUMN_DEFS,
  buildRuntimeLogTableGridLayout,
  buildSecurityAuditTableGridLayout,
  buildToolCallTableGridLayout,
  countLogLines,
  filterToolCallLogs,
  formatLogClockTime,
  formatToolCallCopyLine,
  formatToolCallDuration,
  getToolCallOutcomeLabelKey,
  getToolCallOutcomeTone,
  isToolCallSuccess,
  sanitizeToolCallLogEntry,
  shouldCollapseRuntimeLogMessage,
  shouldCollapseToolCallDetails,
} from '../../../../../features/coding/plugins/utils/pluginLogsHelpers.ts';

const makeToolEntry = (
  overrides: Partial<PluginToolCallLogEntry> = {},
): PluginToolCallLogEntry => ({
  id: 'call-1',
  at: '2026-01-02T03:04:05.000Z',
  toolName: 'web_search',
  outcome: 'success',
  durationMs: 42,
  apiKeyId: 'key-1',
  apiKeyName: '默认密钥',
  callerAgent: 'claude-code',
  summary: 'queries=[demo] · mode=balanced',
  errorMessage: null,
  ...overrides,
});

test('runtime log table layout keeps the default flexible template', () => {
  assert.equal(RUNTIME_LOG_TABLE_COLUMN_DEFS.length, 4);
  assert.deepEqual(buildRuntimeLogTableGridLayout(), {
    gridTemplateColumns:
      'minmax(80px, 0.6fr) minmax(52px, 0.4fr) minmax(96px, 0.9fr) minmax(260px, 3fr)',
    minWidth: 536,
  });
});

test('runtime log table layout applies, clamps and resets custom widths', () => {
  assert.deepEqual(
    buildRuntimeLogTableGridLayout({ time: 64, level: 44, source: 64, message: 140 }),
    {
      gridTemplateColumns: '64px 44px 64px 140px',
      minWidth: 360,
    },
  );
  assert.deepEqual(buildRuntimeLogTableGridLayout({ message: 10, time: 5000 }), {
    gridTemplateColumns: '1200px minmax(52px, 0.4fr) minmax(96px, 0.9fr) 140px',
    minWidth: 1200 + 52 + 96 + 140 + 24 + 24,
  });
});

test('tool call table layout covers six columns and custom widths', () => {
  assert.equal(TOOL_CALL_TABLE_COLUMN_DEFS.length, 6);
  assert.deepEqual(buildToolCallTableGridLayout(), {
    gridTemplateColumns:
      'minmax(80px, 0.55fr) minmax(60px, 0.45fr) minmax(140px, 1.1fr) '
      + 'minmax(70px, 0.55fr) minmax(150px, 1.1fr) minmax(260px, 2.6fr)',
    minWidth: 824,
  });
  assert.deepEqual(buildToolCallTableGridLayout({ details: 10, tool: 220 }), {
    gridTemplateColumns:
      'minmax(80px, 0.55fr) minmax(60px, 0.45fr) 220px '
      + 'minmax(70px, 0.55fr) minmax(150px, 1.1fr) 140px',
    minWidth: 80 + 60 + 220 + 70 + 150 + 140 + 40 + 24,
  });
});

test('security audit table layout covers five columns and custom widths', () => {
  assert.equal(SECURITY_AUDIT_TABLE_COLUMN_DEFS.length, 5);
  assert.deepEqual(buildSecurityAuditTableGridLayout(), {
    gridTemplateColumns:
      'minmax(140px, 0.9fr) minmax(64px, 0.5fr) minmax(120px, 1fr) '
      + 'minmax(104px, 0.8fr) minmax(280px, 3fr)',
    minWidth: 764,
  });
  assert.deepEqual(buildSecurityAuditTableGridLayout({ subject: 10 }), {
    gridTemplateColumns:
      'minmax(140px, 0.9fr) minmax(64px, 0.5fr) minmax(120px, 1fr) '
      + 'minmax(104px, 0.8fr) 160px',
    minWidth: 140 + 64 + 120 + 104 + 160 + 32 + 24,
  });
});

test('formatToolCallDuration renders milliseconds under 1s and seconds from 1s', () => {
  assert.equal(formatToolCallDuration(0), '0 ms');
  assert.equal(formatToolCallDuration(42), '42 ms');
  assert.equal(formatToolCallDuration(999), '999 ms');
  assert.equal(formatToolCallDuration(1000), '1.00 s');
  assert.equal(formatToolCallDuration(1250), '1.25 s');
  assert.equal(formatToolCallDuration(12345), '12.35 s');
  assert.equal(formatToolCallDuration(Number.NaN), '—');
  assert.equal(formatToolCallDuration(-5), '—');
});

test('tool call outcome helpers treat only explicit success as success', () => {
  assert.equal(isToolCallSuccess('success'), true);
  assert.equal(isToolCallSuccess(' SUCCESS '), true);
  assert.equal(isToolCallSuccess('error'), false);
  assert.equal(isToolCallSuccess('timeout'), false);
  assert.equal(isToolCallSuccess(''), false);
  assert.equal(isToolCallSuccess(null), false);

  assert.equal(getToolCallOutcomeTone('success'), 'success');
  assert.equal(getToolCallOutcomeTone('error'), 'error');
  assert.equal(getToolCallOutcomeTone('timeout'), 'error');
  assert.equal(getToolCallOutcomeLabelKey('success'), 'plugins.logs.tools.outcomes.success');
  assert.equal(getToolCallOutcomeLabelKey('error'), 'plugins.logs.tools.outcomes.error');
  assert.equal(getToolCallOutcomeLabelKey('timeout'), null);
});

test('filterToolCallLogs filters by outcome and searches key fields', () => {
  const entries = [
    makeToolEntry({ id: 'call-1', toolName: 'web_search', outcome: 'success', summary: 'queries=[alpha]' }),
    makeToolEntry({
      id: 'call-2',
      toolName: 'web_fetch',
      outcome: 'error',
      apiKeyName: '搜索工具',
      callerAgent: 'codex',
      summary: 'urls=[https://example.com]',
      errorMessage: 'Request timed out',
    }),
    makeToolEntry({
      id: 'call-3',
      toolName: 'custom_tool',
      outcome: 'timeout',
      apiKeyId: 'key-2',
      apiKeyName: null,
      callerAgent: null,
      summary: null,
      errorMessage: 'upstream 504',
    }),
  ];

  assert.equal(filterToolCallLogs(entries, 'all', '').length, 3);
  assert.deepEqual(
    filterToolCallLogs(entries, 'success', '').map((entry) => entry.id),
    ['call-1'],
  );
  assert.deepEqual(
    filterToolCallLogs(entries, 'error', '').map((entry) => entry.id),
    ['call-2', 'call-3'],
  );
  assert.deepEqual(
    filterToolCallLogs(entries, 'all', '  CODEX ').map((entry) => entry.id),
    ['call-2'],
  );
  assert.deepEqual(
    filterToolCallLogs(entries, 'all', '搜索工具').map((entry) => entry.id),
    ['call-2'],
  );
  assert.deepEqual(
    filterToolCallLogs(entries, 'all', 'key-2').map((entry) => entry.id),
    ['call-3'],
  );
  assert.deepEqual(
    filterToolCallLogs(entries, 'all', 'example.com').map((entry) => entry.id),
    ['call-2'],
  );
  assert.deepEqual(
    filterToolCallLogs(entries, 'all', 'timed out').map((entry) => entry.id),
    ['call-2'],
  );
  assert.deepEqual(filterToolCallLogs(entries, 'success', 'web_fetch'), []);
});

test('sanitizeToolCallLogEntry trims and redacts secret-looking fields again', () => {
  const sanitized = sanitizeToolCallLogEntry(makeToolEntry({
    toolName: ' web_search ',
    apiKeyName: 'Bearer abcdef123456',
    callerAgent: '  claude-code ',
    summary: 'api_key=sk-1234567890abcdef',
    errorMessage: 'password=hunter2',
  }));
  assert.equal(sanitized.toolName, 'web_search');
  assert.equal(sanitized.apiKeyName, 'Bearer ***');
  assert.equal(sanitized.callerAgent, 'claude-code');
  assert.equal(sanitized.summary, 'api_key=***');
  assert.equal(sanitized.errorMessage, 'password=***');
  assert.equal(sanitizeToolCallLogEntry(makeToolEntry({ summary: '   ' })).summary, null);
  assert.equal(sanitizeToolCallLogEntry(makeToolEntry({ errorMessage: null })).errorMessage, null);
});

test('formatToolCallCopyLine builds a compact redacted line', () => {
  assert.equal(
    formatToolCallCopyLine(makeToolEntry(), '12:00:00'),
    '[12:00:00] · [success] · web_search · 42 ms · key=默认密钥 · '
      + 'caller=claude-code · summary=queries=[demo] · mode=balanced',
  );
  assert.equal(
    formatToolCallCopyLine(
      makeToolEntry({
        at: 'not-a-date',
        outcome: 'error',
        durationMs: 1250,
        apiKeyName: null,
        apiKeyId: null,
        callerAgent: null,
        summary: null,
        errorMessage: 'Bearer abcdef123456',
      }),
    ),
    '[-] · [error] · web_search · 1.25 s · error=Bearer ***',
  );
  const redacted = formatToolCallCopyLine(
    makeToolEntry({ summary: 'api_key=sk-1234567890abcdef', apiKeyName: 'sk-1234567890abcdef' }),
    '12:00:00',
  );
  assert.ok(!redacted.includes('sk-1234567890abcdef'));
  assert.ok(redacted.includes('key=***'));
  assert.ok(redacted.includes('summary=api_key=***'));
});

test('runtime log collapse helpers count lines and enforce thresholds', () => {
  assert.equal(countLogLines(''), 0);
  assert.equal(countLogLines('single line'), 1);
  assert.equal(countLogLines('a\nb\nc\nd'), 4);
  assert.equal(countLogLines('a\r\nb\rc\n'), 4);

  assert.equal(shouldCollapseRuntimeLogMessage('short message'), false);
  assert.equal(shouldCollapseRuntimeLogMessage('line1\nline2\nline3\nline4'), false);
  assert.equal(shouldCollapseRuntimeLogMessage('line1\nline2\nline3\nline4\nline5'), true);
  assert.equal(shouldCollapseRuntimeLogMessage('x'.repeat(320)), false);
  assert.equal(shouldCollapseRuntimeLogMessage('x'.repeat(321)), true);
  assert.equal(shouldCollapseRuntimeLogMessage('x'.repeat(50), 4, 40), true);
});

test('tool call detail collapse helper checks newlines and length budget', () => {
  assert.equal(shouldCollapseToolCallDetails('short', null), false);
  assert.equal(shouldCollapseToolCallDetails('short', ''), false);
  assert.equal(shouldCollapseToolCallDetails('a\nb', null), true);
  assert.equal(shouldCollapseToolCallDetails(null, 'a\r\nb'), true);
  assert.equal(shouldCollapseToolCallDetails('x'.repeat(100), 'y'.repeat(40)), false);
  assert.equal(shouldCollapseToolCallDetails('x'.repeat(100), 'y'.repeat(41)), true);
  assert.equal(shouldCollapseToolCallDetails('x'.repeat(20), 'y'.repeat(20), 30), true);
});

test('formatLogClockTime returns empty for invalid timestamps', () => {
  assert.equal(formatLogClockTime(''), '');
  assert.equal(formatLogClockTime('   '), '');
  assert.equal(formatLogClockTime('not-a-date'), '');
  assert.equal(formatLogClockTime(null), '');
  assert.equal(formatLogClockTime(undefined), '');
  assert.match(formatLogClockTime('2026-01-02T03:04:05.000Z', 'en-US'), /\d{1,2}:\d{2}:\d{2}/);
});
