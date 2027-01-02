/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type { SecurityAuditRecord } from '../../../../../services/pluginsApi.ts';
import {
  SECURITY_AUDIT_EVENT_LABEL_KEYS,
  SECURITY_AUDIT_OUTCOME_LABEL_KEYS,
  SECURITY_AUDIT_OUTCOME_TONE,
  SECURITY_AUDIT_SUBJECT_COLLAPSE_MAX_ENTRIES,
  formatSecurityAuditCopyLine,
  formatSecurityAuditDetailSummary,
  formatSecurityAuditTime,
  getSecurityAuditEventLabelKey,
  getSecurityAuditOutcomeLabelKey,
  getSecurityAuditOutcomeTone,
  parseSecurityAuditDetailEntries,
  shouldCollapseSecurityAuditSubject,
} from '../../../../../features/coding/plugins/utils/securityAuditHelpers.ts';

const EXPECTED_EVENT_TYPES = [
  'panel.setup',
  'panel.login',
  'panel.login_locked',
  'panel.logout',
  'panel.change_password',
  'security.ip_whitelist_updated',
  'security.ip_whitelist_denied',
  'security.panel_entry_updated',
  'security.panel_entry_denied',
  'security.ip_brute_force_banned',
  'security.ip_ban_removed',
  'security.ip_ban_policy_updated',
  'security.ip_manual_banned',
  'api_key.create',
  'api_key.update',
  'api_key.rotate',
  'api_key.delete',
  'api_key.reveal',
  'api_key.auth_toggled',
  'api_key.network_access_updated',
  'gateway.root_compat_updated',
  'backup.restore',
  'plugin.install',
  'plugin.uninstall',
  'control_api.approval',
];

const makeRecord = (overrides: Partial<SecurityAuditRecord> = {}): SecurityAuditRecord => ({
  id: 1,
  createdAt: new Date(2026, 0, 2, 3, 4, 5).getTime() / 1000,
  eventType: 'api_key.create',
  actor: 'admin',
  clientIp: '127.0.0.1',
  userAgent: 'curl/8.0',
  target: 'key-1',
  outcome: 'success',
  detailJson: JSON.stringify({ name: 'demo' }),
  ...overrides,
});

test('event label key map covers every audit event type with unique i18n keys', () => {
  assert.equal(Object.keys(SECURITY_AUDIT_EVENT_LABEL_KEYS).length, EXPECTED_EVENT_TYPES.length);
  for (const eventType of EXPECTED_EVENT_TYPES) {
    const key = getSecurityAuditEventLabelKey(eventType);
    assert.ok(key, `missing label key for ${eventType}`);
    assert.ok(key.startsWith('plugins.logs.security.events.'), `unexpected key ${key}`);
  }
  assert.equal(
    new Set(Object.values(SECURITY_AUDIT_EVENT_LABEL_KEYS)).size,
    EXPECTED_EVENT_TYPES.length,
  );
  assert.equal(getSecurityAuditEventLabelKey('unknown.event'), null);
});

test('outcome tone maps known outcomes and defaults to neutral', () => {
  assert.equal(getSecurityAuditOutcomeTone('success'), 'success');
  assert.equal(getSecurityAuditOutcomeTone('approved'), 'success');
  for (const outcome of ['failed', 'failure', 'denied', 'locked', 'timeout']) {
    assert.equal(getSecurityAuditOutcomeTone(outcome), 'error');
  }
  assert.equal(
    getSecurityAuditOutcomeLabelKey('failure'),
    getSecurityAuditOutcomeLabelKey('failed'),
  );
  assert.equal(getSecurityAuditOutcomeTone('info'), 'neutral');
  assert.equal(getSecurityAuditOutcomeTone('unknown'), 'neutral');
  assert.equal(getSecurityAuditOutcomeTone(''), 'neutral');

  assert.deepEqual(
    Object.keys(SECURITY_AUDIT_OUTCOME_TONE).sort(),
    Object.keys(SECURITY_AUDIT_OUTCOME_LABEL_KEYS).sort(),
  );
  for (const outcome of Object.keys(SECURITY_AUDIT_OUTCOME_TONE)) {
    assert.ok(getSecurityAuditOutcomeLabelKey(outcome)?.startsWith('plugins.logs.security.outcomes.'));
  }
  assert.equal(getSecurityAuditOutcomeLabelKey('unknown'), null);
});

test('formatSecurityAuditTime renders local YYYY-MM-DD HH:mm:ss', () => {
  const timestamp = new Date(2026, 0, 2, 3, 4, 5).getTime() / 1000;
  assert.equal(formatSecurityAuditTime(timestamp), '2026-01-02 03:04:05');
  assert.equal(formatSecurityAuditTime(0), '');
  assert.equal(formatSecurityAuditTime(-1), '');
  assert.equal(formatSecurityAuditTime(Number.NaN), '');
});

test('formatSecurityAuditDetailSummary parses objects into compact key=value summaries', () => {
  assert.equal(
    formatSecurityAuditDetailSummary(JSON.stringify({ name: 'demo', enabled: true, count: 3 })),
    'name=demo · enabled=true · count=3',
  );
  assert.equal(
    formatSecurityAuditDetailSummary(JSON.stringify({ options: { a: 1 } })),
    'options={"a":1}',
  );
  assert.equal(
    formatSecurityAuditDetailSummary(JSON.stringify({ name: 'demo', remark: '' })),
    'name=demo',
  );
});

test('formatSecurityAuditDetailSummary returns empty for empty, invalid or non-object input', () => {
  assert.equal(formatSecurityAuditDetailSummary(null), '');
  assert.equal(formatSecurityAuditDetailSummary(undefined), '');
  assert.equal(formatSecurityAuditDetailSummary(''), '');
  assert.equal(formatSecurityAuditDetailSummary('   '), '');
  assert.equal(formatSecurityAuditDetailSummary('{bad json'), '');
  assert.equal(formatSecurityAuditDetailSummary('{}'), '');
  assert.equal(formatSecurityAuditDetailSummary('[1,2]'), '');
  assert.equal(formatSecurityAuditDetailSummary('42'), '');
  assert.equal(formatSecurityAuditDetailSummary('"text"'), '');
});

test('formatSecurityAuditDetailSummary redacts secret-looking values again', () => {
  assert.equal(
    formatSecurityAuditDetailSummary(JSON.stringify({
      apiKey: 'sk-1234567890abcdef',
      name: 'demo',
    })),
    'apiKey=*** · name=demo',
  );
  assert.equal(
    formatSecurityAuditDetailSummary(JSON.stringify({ password: 'hunter2' })),
    'password=***',
  );
  assert.equal(
    formatSecurityAuditDetailSummary(JSON.stringify({ note: 'Bearer abcdef123456' })),
    'note=Bearer ***',
  );
});

test('parseSecurityAuditDetailEntries parses ordered redacted key/value pairs', () => {
  assert.deepEqual(
    parseSecurityAuditDetailEntries(JSON.stringify({
      name: 'demo',
      enabled: true,
      count: 3,
      empty: '',
      nested: { a: 1 },
    })),
    [
      { key: 'name', value: 'demo' },
      { key: 'enabled', value: 'true' },
      { key: 'count', value: '3' },
      { key: 'nested', value: '{"a":1}' },
    ],
  );
  assert.deepEqual(
    parseSecurityAuditDetailEntries(JSON.stringify({
      apiKey: 'sk-1234567890abcdef',
      password: 'hunter2',
      note: 'Bearer abcdef123456',
    })),
    [
      { key: 'apiKey', value: '***' },
      { key: 'password', value: '***' },
      { key: 'note', value: 'Bearer ***' },
    ],
  );
  assert.equal(
    parseSecurityAuditDetailEntries(JSON.stringify({ name: 'demo', enabled: true, count: 3 }))
      .map((entry) => `${entry.key}=${entry.value}`)
      .join(' · '),
    formatSecurityAuditDetailSummary(
      JSON.stringify({ name: 'demo', enabled: true, count: 3 }),
    ),
  );
});

test('parseSecurityAuditDetailEntries returns empty for empty, invalid or non-object input', () => {
  assert.deepEqual(parseSecurityAuditDetailEntries(null), []);
  assert.deepEqual(parseSecurityAuditDetailEntries(undefined), []);
  assert.deepEqual(parseSecurityAuditDetailEntries(''), []);
  assert.deepEqual(parseSecurityAuditDetailEntries('   '), []);
  assert.deepEqual(parseSecurityAuditDetailEntries('{bad json'), []);
  assert.deepEqual(parseSecurityAuditDetailEntries('{}'), []);
  assert.deepEqual(parseSecurityAuditDetailEntries('[1,2]'), []);
  assert.deepEqual(parseSecurityAuditDetailEntries('42'), []);
  assert.deepEqual(parseSecurityAuditDetailEntries('"text"'), []);
});

test('shouldCollapseSecurityAuditSubject collapses long, multi-line or entry-heavy subjects', () => {
  const shortEntries = [
    { key: 'name', value: 'demo' },
    { key: 'enabled', value: 'true' },
  ];
  assert.equal(shouldCollapseSecurityAuditSubject('admin', 'key-1', shortEntries), false);
  assert.equal(shouldCollapseSecurityAuditSubject('', '', []), false);

  // Embedded newlines always collapse.
  assert.equal(
    shouldCollapseSecurityAuditSubject('admin', 'key-1', [{ key: 'summary', value: 'a\nb' }]),
    true,
  );
  assert.equal(shouldCollapseSecurityAuditSubject('ad\nmin', 'key-1', shortEntries), true);
  assert.equal(shouldCollapseSecurityAuditSubject('admin', 'key\n1', shortEntries), true);

  // Too many entries collapses even when each is short.
  const manyEntries = Array.from(
    { length: SECURITY_AUDIT_SUBJECT_COLLAPSE_MAX_ENTRIES + 1 },
    (_, index) => ({ key: `k${index}`, value: 'v' }),
  );
  assert.equal(shouldCollapseSecurityAuditSubject('', '', manyEntries), true);
  assert.equal(
    shouldCollapseSecurityAuditSubject(
      '',
      '',
      manyEntries.slice(0, SECURITY_AUDIT_SUBJECT_COLLAPSE_MAX_ENTRIES),
    ),
    false,
  );

  // Long combined content collapses; the threshold can be overridden.
  const longEntries = [{ key: 'summary', value: 'x'.repeat(80) }];
  assert.equal(shouldCollapseSecurityAuditSubject('', '', longEntries), false);
  assert.equal(
    shouldCollapseSecurityAuditSubject('admin', 'target', longEntries, 40),
    true,
  );
});

test('formatSecurityAuditCopyLine builds a compact redacted audit line', () => {
  const record = makeRecord();
  const time = formatSecurityAuditTime(record.createdAt);
  assert.equal(
    formatSecurityAuditCopyLine(record, '创建 API 密钥', '成功'),
    `[${time}] · [api_key.create] · 创建 API 密钥 · [成功] · ip=127.0.0.1 · actor=admin · target=key-1 · name=demo · ua=curl/8.0`,
  );
});

test('formatSecurityAuditCopyLine falls back to dashes for missing fields', () => {
  const record = makeRecord({
    createdAt: 0,
    eventType: 'unknown.event',
    actor: null,
    clientIp: null,
    userAgent: null,
    target: null,
    outcome: 'failed',
    detailJson: null,
  });
  assert.equal(
    formatSecurityAuditCopyLine(record, '未知事件', '失败'),
    '[-] · [unknown.event] · 未知事件 · [失败] · ip=- · actor=- · target=-',
  );
  assert.equal(
    formatSecurityAuditCopyLine(record, '', ''),
    '[-] · [unknown.event] · unknown.event · [failed] · ip=- · actor=- · target=-',
  );
});

test('formatSecurityAuditCopyLine redacts secrets in target, detail and user agent', () => {
  const record = makeRecord({
    target: 'sk-1234567890abcdef',
    userAgent: 'Bearer abcdef123456',
    detailJson: JSON.stringify({ password: 'hunter2', name: 'demo' }),
  });
  const line = formatSecurityAuditCopyLine(record, '创建 API 密钥', '成功');
  assert.ok(line.includes('target=***'));
  assert.ok(line.includes('password=*** · name=demo'));
  assert.ok(line.includes('ua=Bearer ***'));
  assert.ok(!line.includes('sk-1234567890abcdef'));
  assert.ok(!line.includes('hunter2'));
  assert.ok(!line.includes('abcdef123456'));
});
