/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type {
  ApiKeyRateLimitConfig,
  PluginApiKeyView,
} from '../../../../../services/pluginsApi.ts';
import {
  apiKeyRateLimitToChannelConfig,
  apiKeyViewToLimitsDraft,
  createEmptyApiKeyLimitsDraft,
  draftToApiKeyCreateLimits,
  draftToApiKeyUpdateLimits,
  formatApiKeyCostLimit,
  formatApiKeyLimitValidationError,
  formatApiKeyLimitsSummaryChips,
  formatApiKeyRateLimitSummaryChips,
  getApiKeyQuotaSeverity,
  hasActiveApiKeyLimits,
  parseApiKeyCostNumber,
  validateApiKeyLimitsDraft,
  type ApiKeyLimitValidationIssue,
  type ApiKeyLimitsDraft,
} from '../../../../../features/coding/plugins/utils/apiKeyLimitHelpers.ts';

const FAKE_LABELS: Record<string, string> = {
  'plugins.apiKeys.limits.errors.invalidCost': 'invalid-cost',
  'plugins.apiKeys.limits.errors.invalidRequests': 'invalid-requests',
  'plugins.accounts.rateLimit.fields.rpm': 'RPM',
  'plugins.accounts.rateLimit.fields.rph': 'RPH',
  'plugins.accounts.rateLimit.fields.rpd': 'RPD',
  'plugins.accounts.rateLimit.fields.tpm': 'TPM',
  'plugins.accounts.rateLimit.fields.maxConcurrent': 'max-concurrent',
  'plugins.accounts.rateLimit.fields.queueSize': 'queue-size',
  'plugins.accounts.rateLimit.fields.queueTimeoutMs': 'queue-timeout',
  'plugins.accounts.rateLimit.errors.negative': '{{field}} negative',
  'plugins.accounts.rateLimit.errors.invalidInteger': '{{field}} invalid-integer',
  'plugins.accounts.rateLimit.errors.queueSizeRequiresConcurrency': 'queue-size requires-concurrency',
  'plugins.accounts.rateLimit.errors.queueTimeoutRequiresConcurrency': 'queue-timeout requires-concurrency',
};

const fakeT = ((key: string, options?: Record<string, unknown>) => {
  let text = FAKE_LABELS[key] ?? key;
  for (const [optionKey, optionValue] of Object.entries(options ?? {})) {
    text = text.replace(`{{${optionKey}}}`, String(optionValue));
  }
  return text;
}) as unknown as Parameters<typeof formatApiKeyLimitValidationError>[0];

function makeDraft(overrides: Partial<ApiKeyLimitsDraft> = {}): ApiKeyLimitsDraft {
  return { ...createEmptyApiKeyLimitsDraft(), ...overrides };
}

function makeKey(overrides: Partial<PluginApiKeyView> = {}): PluginApiKeyView {
  return {
    id: 'key-1',
    name: 'Key',
    remark: '',
    keyPrefix: 'sk-atb-',
    keyLast4: 'abcd',
    keyPreview: 'sk-atb-••••••••abcd',
    enabled: true,
    channelScope: 'all',
    allowedChannelIds: [],
    toolScope: 'all',
    allowedToolNames: [],
    allowedModels: [],
    allowedIps: [],
    createdAt: '2026-01-01T00:00:00Z',
    updatedAt: '2026-01-01T00:00:00Z',
    usage: {
      requestCount: 0,
      successCount: 0,
      inputTokens: 0,
      outputTokens: 0,
      cacheReadTokens: 0,
      cacheCreationTokens: 0,
      totalTokens: 0,
      totalCostUsd: '0',
      lastUsedAt: null,
    },
    ...overrides,
  };
}

test('createEmptyApiKeyLimitsDraft returns a blank fixed-window draft', () => {
  assert.deepEqual(createEmptyApiKeyLimitsDraft(), {
    maxTotalCostUsd: '',
    maxTotalRequests: '',
    windowMode: 'fixed',
    rpm: '',
    rph: '',
    rpd: '',
    tpm: '',
    maxConcurrent: '',
    queueSize: '',
    queueTimeoutMs: '',
  });
});

test('apiKeyViewToLimitsDraft maps persisted limits and ignores zero/null values', () => {
  const item = makeKey({
    rateLimit: {
      windowMode: 'sliding',
      rpm: 30,
      rph: 0,
      rpd: null,
      tpm: 12000,
      maxConcurrent: 3,
      queueSize: 10,
      queueTimeoutMs: 500,
    },
    maxTotalCostUsd: ' 10.25 ',
    maxTotalRequests: 1000,
  });
  assert.deepEqual(apiKeyViewToLimitsDraft(item), {
    maxTotalCostUsd: '10.25',
    maxTotalRequests: '1000',
    windowMode: 'sliding',
    rpm: '30',
    rph: '',
    rpd: '',
    tpm: '12000',
    maxConcurrent: '3',
    queueSize: '10',
    queueTimeoutMs: '500',
  });
});

test('apiKeyViewToLimitsDraft treats empty, zero and missing values as unlimited', () => {
  assert.deepEqual(apiKeyViewToLimitsDraft(null), createEmptyApiKeyLimitsDraft());
  assert.deepEqual(apiKeyViewToLimitsDraft(undefined), createEmptyApiKeyLimitsDraft());
  assert.deepEqual(
    apiKeyViewToLimitsDraft(makeKey({
      rateLimit: { windowMode: 'fixed', rpm: 0, maxConcurrent: 0, queueSize: 5 },
      maxTotalCostUsd: '0.00',
      maxTotalRequests: 0,
    })),
    {
      ...createEmptyApiKeyLimitsDraft(),
      // Queue values without a max concurrency are still shown so the user can
      // see and remove the stale entry before saving.
      queueSize: '5',
    },
  );
});

test('apiKeyViewToLimitsDraft rejects invalid cost text and floors fractional integers', () => {
  const draft = apiKeyViewToLimitsDraft(makeKey({
    maxTotalCostUsd: 'abc',
    maxTotalRequests: 12.9,
    rateLimit: { rpm: 2.9, queueTimeoutMs: 1500.8 },
  }));
  assert.equal(draft.maxTotalCostUsd, '');
  assert.equal(draft.maxTotalRequests, '12');
  assert.equal(draft.rpm, '2');
  assert.equal(draft.queueTimeoutMs, '1500');
});

test('draftToApiKeyCreateLimits collapses blank and zero values to null', () => {
  assert.deepEqual(draftToApiKeyCreateLimits(createEmptyApiKeyLimitsDraft()), {
    rateLimit: null,
    maxTotalCostUsd: null,
    maxTotalRequests: null,
  });
  assert.deepEqual(
    draftToApiKeyCreateLimits(makeDraft({
      maxTotalCostUsd: '0',
      maxTotalRequests: '0',
      rpm: '0',
      maxConcurrent: '0',
      queueSize: '5',
    })),
    {
      rateLimit: null,
      maxTotalCostUsd: null,
      maxTotalRequests: null,
    },
  );
});

test('draftToApiKeyCreateLimits builds an active config and quota values', () => {
  const payload = draftToApiKeyCreateLimits(makeDraft({
    maxTotalCostUsd: ' 10.25 ',
    maxTotalRequests: '1000',
    windowMode: 'sliding',
    rpm: '30',
    rph: '100',
    rpd: '500',
    tpm: '12000',
    maxConcurrent: '3',
    queueSize: '10',
    queueTimeoutMs: '1500',
  }));
  assert.deepEqual(payload, {
    rateLimit: {
      windowMode: 'sliding',
      rpm: 30,
      rph: 100,
      rpd: 500,
      tpm: 12000,
      maxConcurrent: 3,
      queueSize: 10,
      queueTimeoutMs: 1500,
    },
    maxTotalCostUsd: '10.25',
    maxTotalRequests: 1000,
  });
});

test('draftToApiKeyCreateLimits drops invalid cost, requests and queue values', () => {
  const payload = draftToApiKeyCreateLimits(makeDraft({
    maxTotalCostUsd: '1.1234567',
    maxTotalRequests: '-3',
    rpm: '10',
    queueSize: '5',
    queueTimeoutMs: '500',
  }));
  assert.deepEqual(payload, {
    rateLimit: {
      windowMode: 'fixed',
      rpm: 10,
      rph: null,
      rpd: null,
      tpm: null,
      maxConcurrent: null,
      queueSize: null,
      queueTimeoutMs: null,
    },
    maxTotalCostUsd: null,
    maxTotalRequests: null,
  });
});

test('draftToApiKeyUpdateLimits always returns explicit clearing values', () => {
  assert.deepEqual(draftToApiKeyUpdateLimits(createEmptyApiKeyLimitsDraft()), {
    rateLimit: {
      windowMode: 'fixed',
      rpm: null,
      rph: null,
      rpd: null,
      tpm: null,
      maxConcurrent: null,
      queueSize: null,
      queueTimeoutMs: null,
    },
    maxTotalCostUsd: '',
    maxTotalRequests: 0,
  });
  assert.deepEqual(
    draftToApiKeyUpdateLimits(makeDraft({
      windowMode: 'sliding',
      maxTotalCostUsd: '0.00',
      maxTotalRequests: '0',
      rpm: '0',
    })),
    {
      rateLimit: {
        windowMode: 'sliding',
        rpm: null,
        rph: null,
        rpd: null,
        tpm: null,
        maxConcurrent: null,
        queueSize: null,
        queueTimeoutMs: null,
      },
      maxTotalCostUsd: '',
      maxTotalRequests: 0,
    },
  );
});

test('draftToApiKeyUpdateLimits keeps active limits and normalizes queue options', () => {
  assert.deepEqual(
    draftToApiKeyUpdateLimits(makeDraft({
      windowMode: 'sliding',
      maxTotalCostUsd: '0.5',
      maxTotalRequests: '250',
      rpm: '30',
      maxConcurrent: '2',
      queueSize: '4',
      queueTimeoutMs: '800',
    })),
    {
      rateLimit: {
        windowMode: 'sliding',
        rpm: 30,
        rph: null,
        rpd: null,
        tpm: null,
        maxConcurrent: 2,
        queueSize: 4,
        queueTimeoutMs: 800,
      },
      maxTotalCostUsd: '0.5',
      maxTotalRequests: 250,
    },
  );
});

test('validateApiKeyLimitsDraft accepts blanks and zero values as unlimited', () => {
  assert.equal(validateApiKeyLimitsDraft(createEmptyApiKeyLimitsDraft()), null);
  assert.equal(
    validateApiKeyLimitsDraft(makeDraft({
      maxTotalCostUsd: '0',
      maxTotalRequests: '0',
      rpm: '0',
      rph: '0',
      rpd: '0',
      tpm: '0',
      maxConcurrent: '0',
      queueSize: '0',
      queueTimeoutMs: '0',
    })),
    null,
  );
});

test('validateApiKeyLimitsDraft accepts valid decimals and integers', () => {
  for (const value of ['0', '0.5', '10.25', '00010.500000', '9999999999.123456']) {
    assert.equal(
      validateApiKeyLimitsDraft(makeDraft({ maxTotalCostUsd: value })),
      null,
      value,
    );
  }
  for (const value of ['0', '1', '1000', '00042']) {
    assert.equal(
      validateApiKeyLimitsDraft(makeDraft({ maxTotalRequests: value })),
      null,
      value,
    );
  }
  assert.equal(
    validateApiKeyLimitsDraft(makeDraft({
      maxTotalCostUsd: ' 10.25 ',
      maxTotalRequests: ' 1000 ',
      rpm: ' 30 ',
    })),
    null,
  );
});

test('validateApiKeyLimitsDraft rejects invalid cost inputs', () => {
  for (const value of ['-1', '+1', '1e3', '.5', '10.', '1,000', 'abc', '1.1234567', 'NaN', 'Infinity']) {
    assert.deepEqual(
      validateApiKeyLimitsDraft(makeDraft({ maxTotalCostUsd: value })),
      { code: 'invalid_max_total_cost' },
      value,
    );
  }
});

test('validateApiKeyLimitsDraft rejects invalid request quota inputs', () => {
  for (const value of ['-1', '1.5', '1e3', 'abc', '1,000', '9007199254740992']) {
    assert.deepEqual(
      validateApiKeyLimitsDraft(makeDraft({ maxTotalRequests: value })),
      { code: 'invalid_max_total_requests' },
      value,
    );
  }
});

test('validateApiKeyLimitsDraft rejects negative and non-integer rate fields', () => {
  assert.deepEqual(
    validateApiKeyLimitsDraft(makeDraft({ rpm: '-5' })),
    { code: 'negative', field: 'rpm' },
  );
  assert.deepEqual(
    validateApiKeyLimitsDraft(makeDraft({ maxConcurrent: '-1' })),
    { code: 'negative', field: 'maxConcurrent' },
  );
  assert.deepEqual(
    validateApiKeyLimitsDraft(makeDraft({ rph: '1.5' })),
    { code: 'invalid_integer', field: 'rph' },
  );
  assert.deepEqual(
    validateApiKeyLimitsDraft(makeDraft({ tpm: '1e3' })),
    { code: 'invalid_integer', field: 'tpm' },
  );
  assert.deepEqual(
    validateApiKeyLimitsDraft(makeDraft({ rpd: '9007199254740992' })),
    { code: 'invalid_integer', field: 'rpd' },
  );
  assert.deepEqual(
    validateApiKeyLimitsDraft(makeDraft({ queueTimeoutMs: '-0.5' })),
    { code: 'invalid_integer', field: 'queueTimeoutMs' },
  );
});

test('validateApiKeyLimitsDraft requires maxConcurrent for queue options', () => {
  assert.deepEqual(
    validateApiKeyLimitsDraft(makeDraft({ queueSize: '5' })),
    { code: 'requires_max_concurrent', field: 'queueSize' },
  );
  assert.deepEqual(
    validateApiKeyLimitsDraft(makeDraft({ maxConcurrent: '0', queueTimeoutMs: '500' })),
    { code: 'requires_max_concurrent', field: 'queueTimeoutMs' },
  );
  assert.equal(
    validateApiKeyLimitsDraft(makeDraft({ maxConcurrent: '2', queueSize: '5', queueTimeoutMs: '500' })),
    null,
  );
  assert.equal(
    validateApiKeyLimitsDraft(makeDraft({ queueSize: '0', queueTimeoutMs: '0' })),
    null,
  );
});

test('validateApiKeyLimitsDraft reports the first error in field order', () => {
  assert.deepEqual(
    validateApiKeyLimitsDraft(makeDraft({
      maxTotalCostUsd: '-1',
      maxTotalRequests: 'abc',
      rpm: '-1',
    })),
    { code: 'invalid_max_total_cost' },
  );
  assert.deepEqual(
    validateApiKeyLimitsDraft(makeDraft({
      maxTotalRequests: 'abc',
      rpm: '-1',
    })),
    { code: 'invalid_max_total_requests' },
  );
  assert.deepEqual(
    validateApiKeyLimitsDraft(makeDraft({ rph: '-1', rpm: 'abc' })),
    { code: 'invalid_integer', field: 'rpm' },
  );
});

test('formatApiKeyLimitValidationError maps every issue to localized copy', () => {
  assert.equal(formatApiKeyLimitValidationError(fakeT, null), null);
  const cases: Array<[ApiKeyLimitValidationIssue, string]> = [
    [{ code: 'invalid_max_total_cost' }, 'invalid-cost'],
    [{ code: 'invalid_max_total_requests' }, 'invalid-requests'],
    [{ code: 'negative', field: 'rpm' }, 'RPM negative'],
    [{ code: 'invalid_integer', field: 'queueTimeoutMs' }, 'queue-timeout invalid-integer'],
    [{ code: 'requires_max_concurrent', field: 'queueSize' }, 'queue-size requires-concurrency'],
    [{ code: 'requires_max_concurrent', field: 'queueTimeoutMs' }, 'queue-timeout requires-concurrency'],
  ];
  for (const [issue, expected] of cases) {
    assert.equal(formatApiKeyLimitValidationError(fakeT, issue), expected);
  }
});

test('hasActiveApiKeyLimits detects quotas and every active rate limiter', () => {
  assert.equal(hasActiveApiKeyLimits(null), false);
  assert.equal(hasActiveApiKeyLimits(undefined), false);
  assert.equal(hasActiveApiKeyLimits(makeKey()), false);
  assert.equal(hasActiveApiKeyLimits(makeKey({ maxTotalCostUsd: '0' })), false);
  assert.equal(hasActiveApiKeyLimits(makeKey({ maxTotalRequests: 0 })), false);
  assert.equal(hasActiveApiKeyLimits(makeKey({ rateLimit: { windowMode: 'sliding' } })), false);
  assert.equal(hasActiveApiKeyLimits(makeKey({ rateLimit: { queueSize: 5 } })), false);
  assert.equal(hasActiveApiKeyLimits(makeKey({ maxTotalCostUsd: '0.5' })), true);
  assert.equal(hasActiveApiKeyLimits(makeKey({ maxTotalRequests: 1 })), true);
  for (const config of [
    { rpm: 1 },
    { rph: 1 },
    { rpd: 1 },
    { tpm: 1 },
    { maxConcurrent: 1 },
  ] as ApiKeyRateLimitConfig[]) {
    assert.equal(hasActiveApiKeyLimits(makeKey({ rateLimit: config })), true);
  }
});

test('apiKeyRateLimitToChannelConfig converts active config and drops inactive fields', () => {
  assert.equal(apiKeyRateLimitToChannelConfig(null), null);
  assert.equal(apiKeyRateLimitToChannelConfig({ windowMode: 'sliding' }), null);
  assert.equal(apiKeyRateLimitToChannelConfig({ queueSize: 5 }), null);
  assert.deepEqual(
    apiKeyRateLimitToChannelConfig({
      windowMode: 'sliding',
      rpm: 30,
      rph: 0,
      tpm: 12000,
      maxConcurrent: 3,
      queueSize: 10,
      queueTimeoutMs: 500,
    }),
    {
      scope: 'channel',
      windowMode: 'sliding',
      rpm: 30,
      rph: null,
      rpd: null,
      tpm: 12000,
      maxConcurrent: 3,
      queueSize: 10,
      queueTimeoutMs: 500,
    },
  );
  assert.deepEqual(apiKeyRateLimitToChannelConfig({ rpm: 10, queueSize: 5 }), {
    scope: 'channel',
    windowMode: 'fixed',
    rpm: 10,
    rph: null,
    rpd: null,
    tpm: null,
    maxConcurrent: null,
    queueSize: null,
    queueTimeoutMs: null,
  });
});

test('formatApiKeyRateLimitSummaryChips renders active dimensions in order', () => {
  assert.deepEqual(formatApiKeyRateLimitSummaryChips(null), []);
  assert.deepEqual(formatApiKeyRateLimitSummaryChips({ windowMode: 'fixed' }), []);
  assert.deepEqual(
    formatApiKeyRateLimitSummaryChips({
      rpm: 30,
      rph: 100,
      rpd: 0,
      tpm: 12000,
      maxConcurrent: 3,
      queueSize: 10,
    }),
    ['RPM 30', 'RPH 100', 'TPM 12000', '并发 3'],
  );
  assert.deepEqual(
    formatApiKeyRateLimitSummaryChips({ maxConcurrent: 2 }, { concurrency: 'Concurrent' }),
    ['Concurrent 2'],
  );
});

test('formatApiKeyLimitsSummaryChips combines quotas and rate limits', () => {
  assert.deepEqual(formatApiKeyLimitsSummaryChips(null), []);
  assert.deepEqual(formatApiKeyLimitsSummaryChips({}), []);
  assert.deepEqual(
    formatApiKeyLimitsSummaryChips({
      maxTotalCostUsd: '10',
      maxTotalRequests: 1000,
      rateLimit: { rpm: 30, maxConcurrent: 3 },
    }),
    ['$10', '1,000 次', 'RPM 30', '并发 3'],
  );
  assert.deepEqual(
    formatApiKeyLimitsSummaryChips(
      {
        maxTotalCostUsd: '10.50',
        maxTotalRequests: 1000,
        rateLimit: { rpm: 30, maxConcurrent: 3 },
      },
      { requests: '{{count}} calls', concurrency: 'Concurrent' },
    ),
    ['$10.5', '1,000 calls', 'RPM 30', 'Concurrent 3'],
  );
  assert.deepEqual(
    formatApiKeyLimitsSummaryChips({
      maxTotalCostUsd: '0',
      maxTotalRequests: 0,
      rateLimit: { rpm: 0, queueSize: 4 },
    }),
    [],
  );
  assert.deepEqual(
    formatApiKeyLimitsSummaryChips(draftToApiKeyCreateLimits(makeDraft({
      maxTotalCostUsd: '0.000001',
      maxTotalRequests: '25',
      rpm: '5',
    }))),
    ['$0.000001', '25 次', 'RPM 5'],
  );
});

test('formatApiKeyCostLimit compacts decimals and normalizes leading/trailing zeros', () => {
  assert.equal(formatApiKeyCostLimit('10'), '$10');
  assert.equal(formatApiKeyCostLimit('10.00'), '$10');
  assert.equal(formatApiKeyCostLimit('10.50'), '$10.5');
  assert.equal(formatApiKeyCostLimit('0010.5000'), '$10.5');
  assert.equal(formatApiKeyCostLimit('0.5'), '$0.5');
  assert.equal(formatApiKeyCostLimit('0.000001'), '$0.000001');
  assert.equal(formatApiKeyCostLimit('0'), '$0');
  assert.equal(formatApiKeyCostLimit('abc'), '$0');
  assert.equal(formatApiKeyCostLimit('1.1234567'), '$0');
  assert.equal(formatApiKeyCostLimit(null), '$0');
});

test('parseApiKeyCostNumber parses valid decimals and rejects invalid strings', () => {
  assert.equal(parseApiKeyCostNumber('1.24'), 1.24);
  assert.equal(parseApiKeyCostNumber(' 0.0000001 '), 1e-7);
  assert.equal(parseApiKeyCostNumber('0'), 0);
  assert.equal(parseApiKeyCostNumber('-1'), null);
  assert.equal(parseApiKeyCostNumber('1e3'), null);
  assert.equal(parseApiKeyCostNumber('abc'), null);
  assert.equal(parseApiKeyCostNumber(''), null);
  assert.equal(parseApiKeyCostNumber(null), null);
});

test('getApiKeyQuotaSeverity classifies normal, warning and exhausted', () => {
  assert.equal(getApiKeyQuotaSeverity(0, null), 'normal');
  assert.equal(getApiKeyQuotaSeverity(0, undefined), 'normal');
  assert.equal(getApiKeyQuotaSeverity(0, 0), 'normal');
  assert.equal(getApiKeyQuotaSeverity(0, -10), 'normal');
  assert.equal(getApiKeyQuotaSeverity(0, 100), 'normal');
  assert.equal(getApiKeyQuotaSeverity(79, 100), 'normal');
  assert.equal(getApiKeyQuotaSeverity(80, 100), 'warning');
  assert.equal(getApiKeyQuotaSeverity(99, 100), 'warning');
  assert.equal(getApiKeyQuotaSeverity(100, 100), 'exhausted');
  assert.equal(getApiKeyQuotaSeverity(150, 100), 'exhausted');
  assert.equal(getApiKeyQuotaSeverity(1.24, 1.5), 'warning');
  assert.equal(getApiKeyQuotaSeverity(1.5, 1.5), 'exhausted');
  assert.equal(getApiKeyQuotaSeverity(Number.NaN, 100), 'normal');
  assert.equal(getApiKeyQuotaSeverity(10, Number.NaN), 'normal');
});
