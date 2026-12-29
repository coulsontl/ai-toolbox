/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type {
  ChannelModelRateLimitRule,
  ChannelRateLimitConfig,
  ChannelRateLimitStatus,
  ModelRateLimitStatus,
} from '../../../../../services/pluginsApi.ts';
import {
  createEmptyModelRateLimitDraft,
  createEmptyRateLimitDraft,
  draftToRateLimitConfig,
  draftToRateLimitPayload,
  findMissingModelIds,
  formatModelRuleSummaryChips,
  formatRateLimitSummaryChips,
  formatRateLimitValidationError,
  formatResetCountdown,
  formatSubjectRateLimitChips,
  getRateLimitSeverity,
  hasActiveRateLimit,
  isModelRuleMissingFromChannel,
  normalizeModelIds,
  rateLimitConfigToDraft,
  validateModelRateLimitRule,
  validateRateLimitDraft,
  type ChannelModelRateLimitDraft,
} from '../../../../../features/coding/plugins/utils/rateLimitHelpers.ts';

const fakeT = ((key: string, options?: { field?: string; modelId?: string }) => {
  if (options?.field) {
    return `${key}|${options.field}`;
  }
  if (options?.modelId) {
    return `${key}|${options.modelId}`;
  }
  return key;
}) as unknown as Parameters<typeof formatRateLimitValidationError>[0];

function modelRuleDraft(
  patch: Partial<ChannelModelRateLimitDraft> = {},
): ChannelModelRateLimitDraft {
  return {
    id: patch.id ?? 'rule-1',
    modelIds: ['gpt-4o'],
    scope: 'channel',
    windowMode: 'fixed',
    rpm: '',
    rph: '',
    rpd: '',
    tpm: '',
    maxConcurrent: '',
    queueSize: '',
    queueTimeoutMs: '',
    ...patch,
  };
}

function activeStatus(
  patch: Partial<ChannelRateLimitStatus> = {},
): ChannelRateLimitStatus {
  return {
    channelId: 'custom-a',
    config: { scope: 'channel', windowMode: 'fixed', rpm: 30, maxConcurrent: 3 },
    exhausted: false,
    overall: {
      subjectKey: '',
      exhausted: false,
      rpm: { current: 4, limit: 30, remaining: 26, resetInSecs: 42, exhausted: false },
      concurrency: {
        inFlight: 1,
        waiting: 0,
        maxConcurrent: 3,
        queueSize: null,
        queueTimeoutMs: null,
        exhausted: false,
      },
    },
    subjects: [],
    ...patch,
  };
}

test('createEmptyRateLimitDraft returns a blank channel-scoped draft', () => {
  assert.deepEqual(createEmptyRateLimitDraft(), {
    scope: 'channel',
    windowMode: 'fixed',
    rpm: '',
    rph: '',
    rpd: '',
    tpm: '',
    maxConcurrent: '',
    queueSize: '',
    queueTimeoutMs: '',
    modelRules: [],
  });
});

test('createEmptyModelRateLimitDraft creates unique ids and accepts overrides', () => {
  const first = createEmptyModelRateLimitDraft();
  const second = createEmptyModelRateLimitDraft();
  assert.notEqual(first.id, second.id);
  assert.deepEqual(first.modelIds, []);
  assert.equal(first.scope, 'channel');
  assert.equal(first.windowMode, 'fixed');
  assert.equal(first.rpm, '');
  const custom = createEmptyModelRateLimitDraft({
    id: 'fixed-id',
    modelIds: ['gpt-4o'],
    scope: 'per_credential',
    windowMode: 'sliding',
    rpm: '5',
  });
  assert.equal(custom.id, 'fixed-id');
  assert.deepEqual(custom.modelIds, ['gpt-4o']);
  assert.equal(custom.scope, 'per_credential');
  assert.equal(custom.windowMode, 'sliding');
  assert.equal(custom.rpm, '5');
});

test('normalizeModelIds trims, drops blanks and dedupes case-insensitively preserving order', () => {
  assert.deepEqual(
    normalizeModelIds([' gpt-4o ', '', 'GPT-4O', 'claude', '   ', 'claude']),
    ['gpt-4o', 'claude'],
  );
  assert.deepEqual(normalizeModelIds([]), []);
  assert.deepEqual(normalizeModelIds(null), []);
  assert.deepEqual(normalizeModelIds(undefined), []);
});

test('rateLimitConfigToDraft maps numbers to strings and zero/null to blank', () => {
  assert.deepEqual(rateLimitConfigToDraft(null), createEmptyRateLimitDraft());
  const draft = rateLimitConfigToDraft({
    scope: 'per_credential',
    windowMode: 'sliding',
    rpm: 30,
    rph: 0,
    rpd: null,
    tpm: 12000,
    maxConcurrent: 2,
    queueSize: 5,
    queueTimeoutMs: 500,
  });
  assert.equal(draft.scope, 'per_credential');
  assert.equal(draft.windowMode, 'sliding');
  assert.equal(draft.rpm, '30');
  assert.equal(draft.rph, '');
  assert.equal(draft.rpd, '');
  assert.equal(draft.tpm, '12000');
  assert.equal(draft.maxConcurrent, '2');
  assert.equal(draft.queueSize, '5');
  assert.equal(draft.queueTimeoutMs, '500');
  assert.deepEqual(draft.modelRules, []);
});

test('rateLimitConfigToDraft maps model rules and skips empty model ids', () => {
  const draft = rateLimitConfigToDraft({
    scope: 'channel',
    windowMode: 'fixed',
    modelRules: [
      {
        modelIds: [' gpt-4o ', 'GPT-4O', 'claude'],
        scope: 'per_credential',
        windowMode: 'sliding',
        rpm: 5,
        rph: 0,
        rpd: null,
        tpm: 9000,
        maxConcurrent: 2,
        queueSize: 3,
        queueTimeoutMs: 500,
      },
      { modelIds: ['   ', ''], scope: 'channel', windowMode: 'fixed', rpm: 10 },
    ],
  });
  assert.equal(draft.modelRules.length, 1);
  const [rule] = draft.modelRules;
  assert.equal(rule.id, 'saved-model-rule-0');
  assert.deepEqual(rule.modelIds, ['gpt-4o', 'claude']);
  assert.equal(rule.scope, 'per_credential');
  assert.equal(rule.windowMode, 'sliding');
  assert.equal(rule.rpm, '5');
  assert.equal(rule.rph, '');
  assert.equal(rule.rpd, '');
  assert.equal(rule.tpm, '9000');
  assert.equal(rule.maxConcurrent, '2');
  assert.equal(rule.queueSize, '3');
  assert.equal(rule.queueTimeoutMs, '500');
});

test('draftToRateLimitConfig round-trips and normalizes empty/zero values', () => {
  const config = {
    scope: 'per_credential' as const,
    windowMode: 'sliding' as const,
    rpm: 30,
    rph: 100,
    rpd: 500,
    tpm: 12000,
    maxConcurrent: 3,
    queueSize: 10,
    queueTimeoutMs: 1500,
  };
  assert.deepEqual(draftToRateLimitConfig(rateLimitConfigToDraft(config)), config);
  assert.equal(
    draftToRateLimitConfig(rateLimitConfigToDraft({ scope: 'channel', windowMode: 'fixed' })),
    null,
  );
  assert.deepEqual(
    draftToRateLimitConfig({
      ...createEmptyRateLimitDraft(),
      rpm: '0',
      rpd: ' 25 ',
      maxConcurrent: '0',
      queueSize: '4',
    }),
    {
      scope: 'channel',
      windowMode: 'fixed',
      rpm: null,
      rph: null,
      rpd: 25,
      tpm: null,
      maxConcurrent: null,
      queueSize: null,
      queueTimeoutMs: null,
    },
  );
});

test('draftToRateLimitConfig keeps valid model rules when channel defaults are empty', () => {
  const config = draftToRateLimitConfig({
    ...createEmptyRateLimitDraft(),
    modelRules: [
      modelRuleDraft({
        id: 'rule-1',
        modelIds: [' gpt-4o '],
        rpm: '5',
        rph: '0',
        maxConcurrent: '2',
        queueSize: '3',
        queueTimeoutMs: '500',
      }),
      modelRuleDraft({ id: 'rule-2', modelIds: [], rpm: '10' }),
      modelRuleDraft({ id: 'rule-3', modelIds: ['claude'], rpm: '0' }),
      modelRuleDraft({
        id: 'rule-4',
        modelIds: ['gemini', 'GEMINI', 'claude-sonnet'],
        scope: 'per_credential',
        windowMode: 'sliding',
        tpm: '12000',
        queueSize: '4',
        queueTimeoutMs: '600',
      }),
    ],
  });
  assert.deepEqual(config, {
    scope: 'channel',
    windowMode: 'fixed',
    rpm: null,
    rph: null,
    rpd: null,
    tpm: null,
    maxConcurrent: null,
    queueSize: null,
    queueTimeoutMs: null,
    modelRules: [
      {
        modelIds: ['gpt-4o'],
        scope: 'channel',
        windowMode: 'fixed',
        rpm: 5,
        rph: null,
        rpd: null,
        tpm: null,
        maxConcurrent: 2,
        queueSize: 3,
        queueTimeoutMs: 500,
      },
      {
        modelIds: ['gemini', 'claude-sonnet'],
        scope: 'per_credential',
        windowMode: 'sliding',
        rpm: null,
        rph: null,
        rpd: null,
        tpm: 12000,
        maxConcurrent: null,
        queueSize: null,
        queueTimeoutMs: null,
      },
    ],
  });
});

test('draftToRateLimitConfig round-trips a config with channel defaults and model rules', () => {
  const rule: ChannelModelRateLimitRule = {
    modelIds: ['gpt-4o', 'claude'],
    scope: 'channel',
    windowMode: 'fixed',
    rpm: 5,
    rph: null,
    rpd: null,
    tpm: null,
    maxConcurrent: null,
    queueSize: null,
    queueTimeoutMs: null,
  };
  const config: ChannelRateLimitConfig = {
    scope: 'channel',
    windowMode: 'fixed',
    rpm: 30,
    rph: null,
    rpd: null,
    tpm: null,
    maxConcurrent: null,
    queueSize: null,
    queueTimeoutMs: null,
    modelRules: [rule],
  };
  assert.deepEqual(draftToRateLimitConfig(rateLimitConfigToDraft(config)), config);
});

test('draftToRateLimitPayload always returns an object so updates can clear', () => {
  const empty = draftToRateLimitPayload({
    ...createEmptyRateLimitDraft(),
    scope: 'per_credential',
    windowMode: 'sliding',
  });
  assert.deepEqual(empty, {
    scope: 'per_credential',
    windowMode: 'sliding',
    rpm: null,
    rph: null,
    rpd: null,
    tpm: null,
    maxConcurrent: null,
    queueSize: null,
    queueTimeoutMs: null,
    modelRules: [],
  });
  const active = draftToRateLimitPayload({
    ...createEmptyRateLimitDraft(),
    rpm: '12',
    maxConcurrent: '2',
    queueSize: '1',
  });
  assert.equal(active.rpm, 12);
  assert.equal(active.maxConcurrent, 2);
  assert.equal(active.queueSize, 1);
  assert.deepEqual(active.modelRules, []);

  const modelOnly = draftToRateLimitPayload({
    ...createEmptyRateLimitDraft(),
    modelRules: [modelRuleDraft({ modelIds: ['gpt-4o', 'claude'], rpm: '5' })],
  });
  assert.equal(modelOnly.rpm, null);
  assert.equal(modelOnly.modelRules?.length, 1);
  assert.deepEqual(modelOnly.modelRules?.[0].modelIds, ['gpt-4o', 'claude']);
  assert.equal(modelOnly.modelRules?.[0].rpm, 5);
});

test('validateRateLimitDraft accepts blanks and zeros, rejects bad numbers', () => {
  assert.equal(validateRateLimitDraft(createEmptyRateLimitDraft()), null);
  assert.equal(
    validateRateLimitDraft({ ...createEmptyRateLimitDraft(), rpm: '0', queueSize: '0' }),
    null,
  );
  assert.deepEqual(
    validateRateLimitDraft({ ...createEmptyRateLimitDraft(), rpm: '-1' }),
    { code: 'negative', field: 'rpm' },
  );
  assert.deepEqual(
    validateRateLimitDraft({ ...createEmptyRateLimitDraft(), tpm: '1.5' }),
    { code: 'invalid_integer', field: 'tpm' },
  );
  assert.deepEqual(
    validateRateLimitDraft({ ...createEmptyRateLimitDraft(), maxConcurrent: 'abc' }),
    { code: 'invalid_integer', field: 'maxConcurrent' },
  );
  assert.deepEqual(
    validateRateLimitDraft({ ...createEmptyRateLimitDraft(), queueTimeoutMs: '-20' }),
    { code: 'negative', field: 'queueTimeoutMs' },
  );
});

test('validateRateLimitDraft requires maxConcurrent for queue options', () => {
  assert.deepEqual(
    validateRateLimitDraft({ ...createEmptyRateLimitDraft(), queueSize: '2' }),
    { code: 'requires_max_concurrent', field: 'queueSize' },
  );
  assert.deepEqual(
    validateRateLimitDraft({ ...createEmptyRateLimitDraft(), queueTimeoutMs: '500' }),
    { code: 'requires_max_concurrent', field: 'queueTimeoutMs' },
  );
  assert.deepEqual(
    validateRateLimitDraft({
      ...createEmptyRateLimitDraft(),
      maxConcurrent: '0',
      queueSize: '2',
    }),
    { code: 'requires_max_concurrent', field: 'queueSize' },
  );
  assert.equal(
    validateRateLimitDraft({
      ...createEmptyRateLimitDraft(),
      maxConcurrent: '2',
      queueSize: '2',
      queueTimeoutMs: '500',
    }),
    null,
  );
});

test('validateRateLimitDraft validates model rules and points at the rule index', () => {
  const withRules = (...rules: ChannelModelRateLimitDraft[]) => ({
    ...createEmptyRateLimitDraft(),
    modelRules: rules,
  });

  assert.deepEqual(
    validateRateLimitDraft(withRules(modelRuleDraft({ modelIds: ['   '], rpm: '5' }))),
    { code: 'model_ids_required', ruleIndex: 0 },
  );
  assert.deepEqual(
    validateRateLimitDraft(withRules(modelRuleDraft({ modelIds: [] }))),
    { code: 'model_ids_required', ruleIndex: 0 },
  );
  assert.deepEqual(
    validateRateLimitDraft(withRules(
      modelRuleDraft({ id: 'r1', modelIds: ['gpt-4o'], rpm: '5' }),
      modelRuleDraft({ id: 'r2', modelIds: ['GPT-4O'], rpm: '5' }),
    )),
    { code: 'duplicate_model_id', ruleIndex: 1, modelId: 'GPT-4O' },
  );
  assert.deepEqual(
    validateRateLimitDraft(withRules(
      modelRuleDraft({ id: 'r1', modelIds: ['gpt-4o', 'claude'], rpm: '5' }),
      modelRuleDraft({ id: 'r2', modelIds: ['gemini', 'CLAUDE'], rpm: '5' }),
    )),
    { code: 'duplicate_model_id', ruleIndex: 1, modelId: 'CLAUDE' },
  );
  assert.equal(
    validateRateLimitDraft(withRules(
      modelRuleDraft({ id: 'r1', modelIds: ['gpt-4o', 'GPT-4O'], rpm: '5' }),
    )),
    null,
  );
  assert.deepEqual(
    validateRateLimitDraft(withRules(modelRuleDraft({ rpm: '-2' }))),
    { code: 'negative', field: 'rpm', ruleIndex: 0 },
  );
  assert.deepEqual(
    validateRateLimitDraft(withRules(modelRuleDraft({ tpm: '1.5' }))),
    { code: 'invalid_integer', field: 'tpm', ruleIndex: 0 },
  );
  assert.deepEqual(
    validateRateLimitDraft(withRules(modelRuleDraft({ queueSize: '2' }))),
    { code: 'requires_max_concurrent', field: 'queueSize', ruleIndex: 0 },
  );
  assert.deepEqual(
    validateRateLimitDraft(withRules(modelRuleDraft({ queueTimeoutMs: '500' }))),
    { code: 'requires_max_concurrent', field: 'queueTimeoutMs', ruleIndex: 0 },
  );
  assert.deepEqual(
    validateRateLimitDraft(withRules(modelRuleDraft({ rpm: '' }))),
    { code: 'model_rule_limit_required', ruleIndex: 0 },
  );
  assert.deepEqual(
    validateRateLimitDraft(withRules(modelRuleDraft({ rpm: '0', rph: '0' }))),
    { code: 'model_rule_limit_required', ruleIndex: 0 },
  );
  assert.equal(
    validateRateLimitDraft(withRules(
      modelRuleDraft({ id: 'r1', modelIds: ['gpt-4o', 'claude'], rpm: '5' }),
      modelRuleDraft({ id: 'r2', modelIds: ['gemini'], maxConcurrent: '2', queueSize: '3' }),
    )),
    null,
  );

  const draft = withRules(
    modelRuleDraft({ id: 'r1', modelIds: ['gpt-4o'], rpm: '5' }),
    modelRuleDraft({ id: 'r2', modelIds: ['claude'], rpm: '' }),
  );
  assert.equal(validateModelRateLimitRule(draft, 0), null);
  assert.deepEqual(validateModelRateLimitRule(draft, 1), {
    code: 'model_rule_limit_required',
    ruleIndex: 1,
  });
  assert.equal(validateModelRateLimitRule(draft, 9), null);
  assert.deepEqual(validateRateLimitDraft(draft), {
    code: 'model_rule_limit_required',
    ruleIndex: 1,
  });
  assert.equal(
    validateRateLimitDraft(draft, { includeModelRules: false }),
    null,
  );
});

test('hasActiveRateLimit detects any positive limiter', () => {
  assert.equal(hasActiveRateLimit(null), false);
  assert.equal(hasActiveRateLimit({ scope: 'channel', windowMode: 'fixed' }), false);
  assert.equal(
    hasActiveRateLimit({ scope: 'channel', windowMode: 'fixed', rpm: 0, tpm: null }),
    false,
  );
  assert.equal(
    hasActiveRateLimit({ scope: 'channel', windowMode: 'fixed', rpd: 5 }),
    true,
  );
  assert.equal(
    hasActiveRateLimit({ scope: 'channel', windowMode: 'fixed', maxConcurrent: 1 }),
    true,
  );
  assert.equal(
    hasActiveRateLimit({
      scope: 'channel',
      windowMode: 'fixed',
      modelRules: [{
        modelIds: ['gpt-4o', 'claude'],
        scope: 'channel',
        windowMode: 'fixed',
        rpm: 5,
      }],
    }),
    true,
  );
  assert.equal(
    hasActiveRateLimit({
      scope: 'channel',
      windowMode: 'fixed',
      modelRules: [{ modelIds: [], scope: 'channel', windowMode: 'fixed', rpm: 5 }],
    }),
    false,
  );
  assert.equal(
    hasActiveRateLimit({
      scope: 'channel',
      windowMode: 'fixed',
      modelRules: [{ modelIds: ['   '], scope: 'channel', windowMode: 'fixed', rpm: 5 }],
    }),
    false,
  );
  assert.equal(
    hasActiveRateLimit({ scope: 'channel', windowMode: 'fixed', modelRules: [] }),
    false,
  );
});

test('isModelRuleMissingFromChannel does not flag when the model list is unknown or empty', () => {
  assert.equal(isModelRuleMissingFromChannel('gpt-4o'), false);
  assert.equal(isModelRuleMissingFromChannel('gpt-4o', []), false);
  assert.equal(isModelRuleMissingFromChannel('   ', [{ id: 'gpt-4o' }]), false);
  assert.equal(isModelRuleMissingFromChannel('', [{ id: 'gpt-4o' }]), false);
});

test('isModelRuleMissingFromChannel matches id and apiId case-insensitively', () => {
  const models = [
    { id: 'gpt-4o', apiId: 'openai/gpt-4o' },
    { id: 'claude-sonnet', apiId: '' },
  ];
  assert.equal(isModelRuleMissingFromChannel(' GPT-4O ', models), false);
  assert.equal(isModelRuleMissingFromChannel('openai/gpt-4o', models), false);
  assert.equal(isModelRuleMissingFromChannel('OPENAI/GPT-4O', models), false);
  assert.equal(isModelRuleMissingFromChannel('claude-sonnet', models), false);
  assert.equal(isModelRuleMissingFromChannel('gpt-4o-mini', models), true);
  assert.equal(isModelRuleMissingFromChannel('x', [{ id: 'a', apiId: '' }]), true);
  assert.equal(isModelRuleMissingFromChannel('api-model', [{ id: 'a', apiId: 'api-model' }]), false);
});

test('findMissingModelIds returns no missing ids when the model list is unknown or empty', () => {
  assert.deepEqual(findMissingModelIds(['gpt-4o']), []);
  assert.deepEqual(findMissingModelIds(['gpt-4o'], []), []);
  assert.deepEqual(findMissingModelIds([], [{ id: 'gpt-4o' }]), []);
  assert.deepEqual(findMissingModelIds(['  ', ''], [{ id: 'gpt-4o' }]), []);
});

test('findMissingModelIds reports only the subset absent from the channel models', () => {
  const models = [
    { id: 'gpt-4o', apiId: 'openai/gpt-4o' },
    { id: 'claude-sonnet', apiId: '' },
  ];
  assert.deepEqual(
    findMissingModelIds([' GPT-4O ', 'openai/gpt-4o', 'claude-sonnet'], models),
    [],
  );
  assert.deepEqual(
    findMissingModelIds(['gpt-4o', 'removed-model', 'CLAUDE-SONNET', 'gone'], models),
    ['removed-model', 'gone'],
  );
});

test('formatResetCountdown renders compact s/m/h/d durations', () => {
  assert.equal(formatResetCountdown(null), '');
  assert.equal(formatResetCountdown(undefined), '');
  assert.equal(formatResetCountdown(0), '');
  assert.equal(formatResetCountdown(-10), '');
  assert.equal(formatResetCountdown(Number.NaN), '');
  assert.equal(formatResetCountdown(1), '1s');
  assert.equal(formatResetCountdown(42), '42s');
  assert.equal(formatResetCountdown(60), '1m');
  assert.equal(formatResetCountdown(90), '1m 30s');
  assert.equal(formatResetCountdown(1092), '18m 12s');
  assert.equal(formatResetCountdown(3600), '1h');
  assert.equal(formatResetCountdown(12000), '3h 20m');
  assert.equal(formatResetCountdown(86400), '1d');
  assert.equal(formatResetCountdown(90000), '1d 1h');
});

test('formatRateLimitSummaryChips shows configured limits without status', () => {
  assert.deepEqual(formatRateLimitSummaryChips(null, null), []);
  const chips = formatRateLimitSummaryChips(
    {
      scope: 'channel',
      windowMode: 'fixed',
      rpm: 30,
      rph: 100,
      rpd: 500,
      maxConcurrent: 3,
    },
    null,
    { concurrency: 'Concurrency' },
  );
  assert.deepEqual(chips.map((chip) => chip.text), [
    'RPM 30',
    'RPH 100',
    'RPD 500',
    'Concurrency 3',
  ]);
  assert.ok(chips.every((chip) => chip.current === null && !chip.warning && !chip.exhausted));
});

test('formatRateLimitSummaryChips prefers live overall counters and flags pressure', () => {
  const status = activeStatus({
    overall: {
      subjectKey: '',
      exhausted: false,
      rpm: { current: 4, limit: 30, remaining: 26, resetInSecs: 42, exhausted: false },
      rph: { current: 24, limit: 30, remaining: 6, resetInSecs: 600, exhausted: false },
      rpd: { current: 30, limit: 30, remaining: 0, resetInSecs: 3600, exhausted: true },
      concurrency: {
        inFlight: 1,
        waiting: 2,
        maxConcurrent: 3,
        queueSize: 4,
        queueTimeoutMs: 500,
        exhausted: false,
      },
    },
    config: {
      scope: 'channel',
      windowMode: 'fixed',
      rpm: 30,
      rph: 30,
      rpd: 30,
      maxConcurrent: 3,
    },
  });
  const chips = formatRateLimitSummaryChips(status.config, status);
  const byKey = Object.fromEntries(chips.map((chip) => [chip.key, chip]));
  assert.equal(byKey.rpm.text, 'RPM 4/30');
  assert.equal(byKey.rpm.current, 4);
  assert.equal(byKey.rpm.resetInSecs, 42);
  assert.equal(byKey.rpm.warning, false);
  assert.equal(byKey.rph.text, 'RPH 24/30');
  assert.equal(byKey.rph.warning, true);
  assert.equal(byKey.rpd.text, 'RPD 30/30');
  assert.equal(byKey.rpd.exhausted, true);
  assert.equal(byKey.rpd.warning, false);
  assert.equal(byKey.concurrency.text, '并发 1/3');
  assert.equal(byKey.concurrency.current, 1);
  assert.equal(byKey.concurrency.waiting, 2);
});

test('formatRateLimitSummaryChips falls back to config for per-credential scope', () => {
  const status: ChannelRateLimitStatus = {
    channelId: 'plugin-a',
    config: { scope: 'per_credential', windowMode: 'fixed', rpm: 10 },
    exhausted: false,
    overall: null,
    subjects: [
      {
        subjectKey: 'acct:a',
        label: 'Account A',
        exhausted: false,
        rpm: { current: 3, limit: 10, remaining: 7, resetInSecs: 20, exhausted: false },
      },
    ],
  };
  const chips = formatRateLimitSummaryChips(status.config, status);
  assert.deepEqual(chips.map((chip) => chip.text), ['RPM 10']);
  const subjectChips = formatSubjectRateLimitChips(status.config, status.subjects[0]);
  assert.deepEqual(subjectChips.map((chip) => chip.text), ['RPM 3/10']);
});

test('formatRateLimitSummaryChips appends a model count chip', () => {
  const rule: ChannelModelRateLimitRule = {
    modelIds: ['gpt-4o', 'claude'],
    scope: 'channel',
    windowMode: 'fixed',
    rpm: 5,
  };
  const modelOnlyConfig: ChannelRateLimitConfig = {
    scope: 'channel',
    windowMode: 'fixed',
    modelRules: [rule, { ...rule, modelIds: ['gemini'] }],
  };
  const modelOnlyChips = formatRateLimitSummaryChips(modelOnlyConfig, null);
  assert.deepEqual(modelOnlyChips.map((chip) => chip.text), ['3 个模型限流']);
  assert.equal(modelOnlyChips[0].key, 'modelRules');
  assert.equal(modelOnlyChips[0].limit, 3);
  assert.equal(modelOnlyChips[0].warning, false);
  assert.deepEqual(
    formatRateLimitSummaryChips(modelOnlyConfig, null, {
      modelRules: '{{count}} models limited',
    }).map((chip) => chip.text),
    ['3 models limited'],
  );

  const combined = formatRateLimitSummaryChips({ ...modelOnlyConfig, rpm: 30 }, null);
  assert.deepEqual(combined.map((chip) => chip.text), ['RPM 30', '3 个模型限流']);

  const statusOnly: ChannelRateLimitStatus = {
    channelId: 'custom-a',
    config: null,
    exhausted: false,
    overall: null,
    subjects: [],
    models: [
      {
        modelId: 'gpt-4o',
        scope: 'channel',
        windowMode: 'fixed',
        exhausted: false,
        overall: null,
        subjects: [],
      },
    ],
  };
  assert.deepEqual(
    formatRateLimitSummaryChips(null, statusOnly).map((chip) => chip.text),
    ['1 个模型限流'],
  );

  const warningStatus: ChannelRateLimitStatus = {
    ...statusOnly,
    config: modelOnlyConfig,
    models: [
      {
        modelId: 'gpt-4o',
        scope: 'channel',
        windowMode: 'fixed',
        exhausted: true,
        overall: null,
        subjects: [],
      },
    ],
  };
  assert.equal(formatRateLimitSummaryChips(modelOnlyConfig, warningStatus)[0].warning, true);
});

test('formatModelRuleSummaryChips shows config limits and live model counters', () => {
  const rule: ChannelModelRateLimitRule = {
    modelIds: ['gpt-4o'],
    scope: 'channel',
    windowMode: 'fixed',
    rpm: 5,
    rph: 20,
  };
  assert.deepEqual(formatModelRuleSummaryChips(null, null), []);
  assert.deepEqual(
    formatModelRuleSummaryChips(rule, null).map((chip) => chip.text),
    ['RPM 5', 'RPH 20'],
  );
  const modelStatus: ModelRateLimitStatus = {
    modelId: 'gpt-4o',
    scope: 'channel',
    windowMode: 'fixed',
    exhausted: false,
    overall: {
      subjectKey: 'model:gpt-4o',
      exhausted: false,
      rpm: { current: 4, limit: 5, remaining: 1, resetInSecs: 30, exhausted: false },
    },
    subjects: [],
  };
  const chips = formatModelRuleSummaryChips(rule, modelStatus);
  const byKey = Object.fromEntries(chips.map((chip) => [chip.key, chip]));
  assert.equal(byKey.rpm.text, 'RPM 4/5');
  assert.equal(byKey.rpm.current, 4);
  assert.equal(byKey.rpm.resetInSecs, 30);
  assert.equal(byKey.rpm.warning, true);
  assert.equal(byKey.rph.text, 'RPH 20');
  assert.equal(byKey.rph.current, null);
});

test('getRateLimitSeverity classifies none, normal, warning and exhausted', () => {
  assert.equal(getRateLimitSeverity(null), 'none');
  assert.equal(getRateLimitSeverity(activeStatus({ config: null, overall: null })), 'none');
  assert.equal(
    getRateLimitSeverity(activeStatus({
      config: { scope: 'channel', windowMode: 'fixed' },
    })),
    'none',
  );
  assert.equal(getRateLimitSeverity(activeStatus()), 'normal');
  assert.equal(
    getRateLimitSeverity(activeStatus({
      overall: {
        subjectKey: '',
        exhausted: false,
        rpm: { current: 24, limit: 30, remaining: 6, resetInSecs: 30, exhausted: false },
      },
    })),
    'warning',
  );
  assert.equal(
    getRateLimitSeverity(activeStatus({
      overall: {
        subjectKey: '',
        exhausted: false,
        concurrency: {
          inFlight: 3,
          waiting: 0,
          maxConcurrent: 3,
          queueSize: null,
          queueTimeoutMs: null,
          exhausted: false,
        },
      },
    })),
    'warning',
  );
  assert.equal(
    getRateLimitSeverity(activeStatus({
      exhausted: true,
      overall: {
        subjectKey: '',
        exhausted: true,
        rpm: { current: 30, limit: 30, remaining: 0, resetInSecs: 10, exhausted: true },
      },
    })),
    'exhausted',
  );
  assert.equal(
    getRateLimitSeverity({
      channelId: 'plugin-a',
      config: { scope: 'per_credential', windowMode: 'fixed', rpm: 10 },
      exhausted: false,
      overall: null,
      subjects: [
        { subjectKey: 'acct:a', exhausted: false, rpm: { current: 1, limit: 10, remaining: 9, exhausted: false } },
        { subjectKey: 'acct:b', exhausted: true, rpm: { current: 10, limit: 10, remaining: 0, exhausted: true } },
      ],
    }),
    'exhausted',
  );
  assert.equal(
    getRateLimitSeverity({
      channelId: 'plugin-a',
      config: { scope: 'per_credential', windowMode: 'fixed', rpm: 10 },
      exhausted: false,
      overall: null,
      subjects: [
        { subjectKey: 'acct:a', exhausted: false, rpm: { current: 1, limit: 10, remaining: 9, exhausted: false } },
      ],
    }),
    'normal',
  );
});

test('getRateLimitSeverity inspects per-model live statuses', () => {
  const rule: ChannelModelRateLimitRule = {
    modelIds: ['gpt-4o'],
    scope: 'channel',
    windowMode: 'fixed',
    rpm: 5,
  };
  const modelOnlyConfig: ChannelRateLimitConfig = {
    scope: 'channel',
    windowMode: 'fixed',
    modelRules: [rule],
  };
  const modelStatus = (
    patch: Partial<ModelRateLimitStatus> = {},
  ): ModelRateLimitStatus => ({
    modelId: 'gpt-4o',
    scope: 'channel',
    windowMode: 'fixed',
    exhausted: false,
    overall: {
      subjectKey: 'model:gpt-4o',
      exhausted: false,
      rpm: { current: 1, limit: 5, remaining: 4, exhausted: false },
    },
    subjects: [],
    ...patch,
  });

  assert.equal(
    getRateLimitSeverity({
      channelId: 'custom-a',
      config: modelOnlyConfig,
      exhausted: false,
      overall: null,
      subjects: [],
      models: [modelStatus()],
    }),
    'normal',
  );
  assert.equal(
    getRateLimitSeverity({
      channelId: 'custom-a',
      config: modelOnlyConfig,
      exhausted: false,
      overall: null,
      subjects: [],
      models: [modelStatus({
        overall: {
          subjectKey: 'model:gpt-4o',
          exhausted: false,
          rpm: { current: 4, limit: 5, remaining: 1, exhausted: false },
        },
      })],
    }),
    'warning',
  );
  assert.equal(
    getRateLimitSeverity({
      channelId: 'custom-a',
      config: modelOnlyConfig,
      exhausted: false,
      overall: null,
      subjects: [],
      models: [modelStatus({ exhausted: true })],
    }),
    'warning',
  );
  assert.equal(
    getRateLimitSeverity({
      channelId: 'custom-a',
      config: modelOnlyConfig,
      exhausted: true,
      overall: null,
      subjects: [],
      models: [modelStatus({ exhausted: true })],
    }),
    'exhausted',
  );
  assert.equal(
    getRateLimitSeverity({
      channelId: 'custom-a',
      config: null,
      exhausted: false,
      overall: null,
      subjects: [],
      models: [modelStatus({ exhausted: true })],
    }),
    'warning',
  );
  assert.equal(
    getRateLimitSeverity({
      channelId: 'custom-a',
      config: modelOnlyConfig,
      exhausted: false,
      overall: {
        subjectKey: '',
        exhausted: false,
        rpm: { current: 4, limit: 5, remaining: 1, exhausted: false },
      },
      subjects: [],
      models: [modelStatus()],
    }),
    'warning',
  );
});

test('formatRateLimitValidationError maps issues to localized keys and field labels', () => {
  assert.equal(formatRateLimitValidationError(fakeT, null), null);
  assert.equal(
    formatRateLimitValidationError(fakeT, { code: 'negative', field: 'rpm' }),
    'plugins.accounts.rateLimit.errors.negative|plugins.accounts.rateLimit.fields.rpm',
  );
  assert.equal(
    formatRateLimitValidationError(fakeT, { code: 'invalid_integer', field: 'queueTimeoutMs' }),
    'plugins.accounts.rateLimit.errors.invalidInteger|plugins.accounts.rateLimit.fields.queueTimeoutMs',
  );
  assert.equal(
    formatRateLimitValidationError(fakeT, { code: 'requires_max_concurrent', field: 'queueSize' }),
    'plugins.accounts.rateLimit.errors.queueSizeRequiresConcurrency',
  );
  assert.equal(
    formatRateLimitValidationError(fakeT, {
      code: 'requires_max_concurrent',
      field: 'queueTimeoutMs',
    }),
    'plugins.accounts.rateLimit.errors.queueTimeoutRequiresConcurrency',
  );
  assert.equal(
    formatRateLimitValidationError(fakeT, { code: 'model_ids_required', ruleIndex: 0 }),
    'plugins.accounts.rateLimit.errors.modelIdsRequired',
  );
  assert.equal(
    formatRateLimitValidationError(fakeT, {
      code: 'duplicate_model_id',
      ruleIndex: 1,
      modelId: 'gpt-4o',
    }),
    'plugins.accounts.rateLimit.errors.duplicateModelId|gpt-4o',
  );
  assert.equal(
    formatRateLimitValidationError(fakeT, { code: 'model_rule_limit_required', ruleIndex: 0 }),
    'plugins.accounts.rateLimit.errors.modelRuleLimitRequired',
  );
  assert.equal(
    formatRateLimitValidationError(fakeT, { code: 'negative', field: 'rpm', ruleIndex: 0 }),
    'plugins.accounts.rateLimit.errors.negative|plugins.accounts.rateLimit.fields.rpm',
  );
});
