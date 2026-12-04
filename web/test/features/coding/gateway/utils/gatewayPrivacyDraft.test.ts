import assert from 'node:assert/strict';
import test from 'node:test';

import {
  availablePrivacyKinds,
  customRulesToJson,
  mergeAllowlist,
  mergePrivacyWords,
  normalizePrivacyValueKind,
  parseAllowlistImport,
  parseCustomRulesJson,
  parsePrivacyWordImport,
  privacyPolicyDraftFromSettings,
} from '../../../../../features/coding/gateway/utils/gatewayPrivacyDraft.ts';
import type {
  GatewayPrivacyCustomRule,
  GatewayPrivacySettings,
} from '../../../../../services/gatewayPrivacyApi.ts';

const baseSettings: GatewayPrivacySettings = {
  enabled: false,
  rules: {
    builtins: ['credentials'],
    custom: [],
    allowlist: [],
  },
  actions: {},
  words: [],
  words_any_case: false,
  words_whole: false,
  keep_key_shape: false,
  notify_masked: false,
  model: { enabled: false, name: null },
  model_scores: {},
  route_to: null,
};

const customRule: GatewayPrivacyCustomRule = {
  id: 'rule-1',
  name: 'Local secret',
  enabled: true,
  kind: 'prefix',
  pattern: 'secret-',
  priority: 200,
  value_kind: 'CUSTOM',
};

test('normalizes value kinds like the backend', () => {
  assert.equal(normalizePrivacyValueKind(' api key '), 'API_KEY');
  assert.equal(normalizePrivacyValueKind('my.custom-kind'), 'MY_CUSTOM_KIND');
  assert.equal(normalizePrivacyValueKind('__Already_Kind__'), 'ALREADY_KIND');
  assert.equal(normalizePrivacyValueKind('café'), 'CAF');
  assert.equal(normalizePrivacyValueKind('   '), 'CUSTOM');
});

test('lists kinds from enabled rules, words and saved custom actions', () => {
  const kinds = availablePrivacyKinds({
    ...baseSettings,
    actions: { EMAIL: 'warn', 'LEGACY.KIND': 'block' },
    words: ['project-codename'],
    rules: {
      ...baseSettings.rules,
      custom: [
        customRule,
        { ...customRule, id: 'rule-2', enabled: false, value_kind: 'DISABLED_KIND' },
      ],
    },
  });

  assert.deepEqual(kinds, ['API_KEY', 'TOKEN', 'TERM', 'CUSTOM', 'LEGACY_KIND']);
});

test('does not surface built-in kinds whose rule is disabled', () => {
  const kinds = availablePrivacyKinds({
    ...baseSettings,
    actions: { EMAIL: 'block' },
    rules: { ...baseSettings.rules, builtins: [] },
  });

  assert.deepEqual(kinds, []);
});

test('lists the PHONE kind when the phone builtin is enabled', () => {
  const kinds = availablePrivacyKinds({
    ...baseSettings,
    rules: { ...baseSettings.rules, builtins: ['credentials', 'phone'] },
  });

  assert.ok(kinds.includes('API_KEY'));
  assert.ok(kinds.includes('PHONE'));
});

test('parses words from lines and commas, trimming and deduplicating', () => {
  assert.deepEqual(
    parsePrivacyWordImport(' alpha, beta\n gamma\n\nalpha , 中文 '),
    ['alpha', 'beta', 'gamma', '中文'],
  );
});

test('merging words keeps the existing order', () => {
  assert.deepEqual(
    mergePrivacyWords(['alpha', 'beta'], ['beta', 'gamma']),
    ['alpha', 'beta', 'gamma'],
  );
});

test('parses one allowlist value per line and preserves spaces', () => {
  assert.deepEqual(
    parseAllowlistImport('first\n second \n\nthird'),
    ['first', ' second ', 'third'],
  );
});

test('merging the allowlist deduplicates exact values', () => {
  assert.deepEqual(
    mergeAllowlist(['first', ' second '], [' second ', 'third']),
    ['first', ' second ', 'third'],
  );
});

test('custom rules round-trip through export JSON', () => {
  const parsed = parseCustomRulesJson(customRulesToJson([customRule]));

  assert.equal(parsed.ok, true);
  if (!parsed.ok) return;
  assert.deepEqual(parsed.rules, [customRule]);
});

test('custom rule import defaults value_kind and enabled', () => {
  const parsed = parseCustomRulesJson(JSON.stringify([{
    id: 'rule-2',
    name: 'Token prefix',
    kind: 'prefix',
    pattern: 'tok-',
    priority: 10,
  }]));

  assert.equal(parsed.ok, true);
  if (!parsed.ok) return;
  assert.deepEqual(parsed.rules[0], {
    id: 'rule-2',
    name: 'Token prefix',
    enabled: true,
    kind: 'prefix',
    pattern: 'tok-',
    priority: 10,
    value_kind: 'CUSTOM',
  });
});

test('custom rule import rejects every malformed field with its index', () => {
  const cases: Array<[unknown, string]> = [
    [{}, 'notArray'],
    [[null], 'notObject'],
    [[{ ...customRule, id: '' }], 'id'],
    [[{ ...customRule, name: ' ' }], 'name'],
    [[{ ...customRule, enabled: 'yes' }], 'enabled'],
    [[{ ...customRule, kind: 'glob' }], 'kind'],
    [[{ ...customRule, pattern: '  ' }], 'pattern'],
    [[{ ...customRule, value_kind: 7 }], 'value_kind'],
    [[{ ...customRule, value_kind: 'x'.repeat(65) }], 'value_kind'],
    [[{ ...customRule, priority: 1.5 }], 'priority'],
    [[{ ...customRule, priority: 2000 }], 'priority'],
  ];

  for (const [payload, reason] of cases) {
    const parsed = parseCustomRulesJson(JSON.stringify(payload));
    assert.equal(parsed.ok, false, reason);
    if (parsed.ok) continue;
    assert.equal(parsed.failure.reason, reason);
    if ('index' in parsed.failure) assert.equal(parsed.failure.index, 0);
  }
});

test('custom rule import reports invalid JSON', () => {
  const parsed = parseCustomRulesJson('{not json');

  assert.equal(parsed.ok, false);
  if (parsed.ok) return;
  assert.equal(parsed.failure.reason, 'invalidJson');
});

test('the draft carries route_to from settings', () => {
  const draft = privacyPolicyDraftFromSettings({ ...baseSettings, route_to: 'local-model' });

  assert.equal(draft.route_to, 'local-model');
});

test('the draft treats settings saved before routing as route_to null', () => {
  const legacySettings = { ...baseSettings } as Partial<GatewayPrivacySettings>;
  delete legacySettings.route_to;

  assert.equal(
    privacyPolicyDraftFromSettings(legacySettings as GatewayPrivacySettings).route_to,
    null,
  );
  assert.equal(privacyPolicyDraftFromSettings(baseSettings).route_to, null);
});

test('the draft clones settings so edits do not mutate the source', () => {
  const settings: GatewayPrivacySettings = {
    ...baseSettings,
    rules: {
      builtins: ['credentials'],
      custom: [customRule],
      allowlist: ['first'],
    },
    words: ['alpha'],
  };
  const draft = privacyPolicyDraftFromSettings(settings);

  draft.rules.builtins.push('email');
  draft.rules.custom[0].name = 'Changed';
  draft.words.push('beta');
  draft.actions.PASSWORD = 'block';

  assert.deepEqual(settings.rules.builtins, ['credentials']);
  assert.equal(settings.rules.custom[0].name, 'Local secret');
  assert.deepEqual(settings.words, ['alpha']);
  assert.deepEqual(settings.actions, {});
});

test('the draft carries keep_key_shape and defaults it to false', () => {
  assert.equal(privacyPolicyDraftFromSettings(baseSettings).keep_key_shape, false);
  assert.equal(
    privacyPolicyDraftFromSettings({ ...baseSettings, keep_key_shape: true }).keep_key_shape,
    true,
  );
});

test('the draft clones model settings and scores without sharing references', () => {
  const settings: GatewayPrivacySettings = {
    ...baseSettings,
    model: { enabled: true, name: 'astrlink-guard' },
    model_scores: { 'astrlink-guard': 0.9 },
  };
  const draft = privacyPolicyDraftFromSettings(settings);
  const modelCopy = draft.model;
  const scoresCopy = draft.model_scores;

  assert.deepEqual(modelCopy, { enabled: true, name: 'astrlink-guard' });
  assert.deepEqual(scoresCopy, { 'astrlink-guard': 0.9 });
  assert.notEqual(modelCopy, settings.model);
  assert.notEqual(scoresCopy, settings.model_scores);

  draft.model.enabled = false;
  draft.model.name = null;
  draft.model_scores['astrlink-guard'] = 0.5;

  assert.deepEqual(settings.model, { enabled: true, name: 'astrlink-guard' });
  assert.equal(settings.model_scores['astrlink-guard'], 0.9);
});
