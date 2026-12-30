import assert from 'node:assert/strict';
import test from 'node:test';

import type {
  GatewayLiveRequestItem,
  GatewayRequestLogFilters,
  GatewayRequestLogItem,
} from '@/services';
import {
  DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS,
  SESSION_USAGE_SYNC_INTERVAL_MAX_SECS,
  SESSION_USAGE_SYNC_INTERVAL_MIN_SECS,
  filterLiveRequests,
  formatLiveElapsedDuration,
  gatewayLivePhaseHintKey,
  gatewayLivePhaseLabelKey,
  mergeLiveAndLoggedRequests,
  parseSessionSyncIntervalSecs,
} from '../../../../../features/coding/gateway/utils/gatewayLiveRequests.ts';

const NOW_MS = Date.parse('2026-12-12T12:00:00+08:00');

const makeLive = (overrides: Partial<GatewayLiveRequestItem> = {}): GatewayLiveRequestItem => ({
  trace_id: 'trace-live',
  cli_key: 'codex',
  app_type: '',
  provider_id: 'provider-zen',
  provider_name: 'ZenMux',
  route_name: 'default',
  method: 'POST',
  path: '/v1/responses',
  requested_model: 'gpt-5.6-sol',
  upstream_model: 'gpt-5.6-sol',
  reasoning_effort: 'high',
  service_tier: null,
  request_kind: 'request',
  transport: 'http',
  phase: 'waiting',
  started_at_ms: NOW_MS - 5_000,
  phase_started_at_ms: NOW_MS - 2_000,
  first_token_ms: null,
  attempt_count: 1,
  is_streaming: true,
  ...overrides,
});

const makeLogged = (traceId: string): GatewayRequestLogItem =>
  ({ trace_id: traceId }) as GatewayRequestLogItem;

const ALL_TIME = { preset: 'all' } as const;
const NO_FILTERS: GatewayRequestLogFilters = {};

test('filterLiveRequests hides live rows when the filter needs a finished request', () => {
  const liveRows = [makeLive()];

  assert.deepEqual(
    filterLiveRequests(liveRows, { data_source: 'session' }, ALL_TIME, NOW_MS),
    [],
  );
  assert.deepEqual(
    filterLiveRequests(liveRows, { only_failed: true }, ALL_TIME, NOW_MS),
    [],
  );
  assert.deepEqual(
    filterLiveRequests(liveRows, { status_code: 200 }, ALL_TIME, NOW_MS),
    [],
  );
  assert.equal(filterLiveRequests(liveRows, NO_FILTERS, ALL_TIME, NOW_MS).length, 1);
});

test('filterLiveRequests drops rows outside a fixed historical range', () => {
  const liveRows = [makeLive({ started_at_ms: NOW_MS - 1_000 })];
  const hourAgo = { toDate: () => new Date(NOW_MS - 3_600_000) };
  const twoHoursAgo = { toDate: () => new Date(NOW_MS - 7_200_000) };

  assert.deepEqual(
    filterLiveRequests(liveRows, NO_FILTERS, { preset: 'yesterday' }, NOW_MS),
    [],
  );
  assert.deepEqual(
    filterLiveRequests(
      liveRows,
      NO_FILTERS,
      { preset: 'custom', customRange: [twoHoursAgo, hourAgo] },
      NOW_MS,
    ),
    [],
  );
  assert.equal(
    filterLiveRequests(
      liveRows,
      NO_FILTERS,
      { preset: 'custom', customRange: [twoHoursAgo, null] },
      NOW_MS,
    ).length,
    1,
  );
});

test('filterLiveRequests applies model-list, CLI, provider and model filters', () => {
  const modelListByKind = makeLive({
    trace_id: 'trace-kind',
    request_kind: 'model_list',
    method: 'GET',
    path: '/v1/models',
    requested_model: null,
    upstream_model: null,
  });
  const modelListByPath = makeLive({
    trace_id: 'trace-path',
    request_kind: 'request',
    method: 'GET',
    path: '/v1/models',
    requested_model: null,
    upstream_model: null,
  });
  const modelRequest = makeLive({ trace_id: 'trace-model' });

  const liveRows = [modelListByKind, modelListByPath, modelRequest];

  assert.deepEqual(
    filterLiveRequests(liveRows, { exclude_model_list: true }, ALL_TIME, NOW_MS)
      .map((row) => row.trace_id),
    ['trace-model'],
  );
  assert.deepEqual(
    filterLiveRequests(liveRows, { cli_key: 'codex' }, ALL_TIME, NOW_MS)
      .map((row) => row.trace_id),
    ['trace-kind', 'trace-path', 'trace-model'],
  );
  assert.deepEqual(
    filterLiveRequests(liveRows, { cli_key: 'claude' }, ALL_TIME, NOW_MS),
    [],
  );

  const pluginRow = makeLive({
    trace_id: 'trace-plugin',
    cli_key: 'agent',
    app_type: 'agent:aider',
  });
  assert.deepEqual(
    filterLiveRequests([pluginRow], { cli_key: 'agent:aider' }, ALL_TIME, NOW_MS)
      .map((row) => row.trace_id),
    ['trace-plugin'],
  );

  // Takeover spelling in `app_type` must not hide a built-in tool whose filter
  // uses the usage spelling.
  const takeoverSpellingRow = makeLive({
    trace_id: 'trace-workbuddy',
    cli_key: 'workbuddy',
    app_type: 'workbuddy_desktop',
  });
  assert.deepEqual(
    filterLiveRequests([takeoverSpellingRow], { cli_key: 'workbuddy' }, ALL_TIME, NOW_MS)
      .map((row) => row.trace_id),
    ['trace-workbuddy'],
  );

  assert.deepEqual(
    filterLiveRequests([modelRequest], { provider_name: 'zenmux' }, ALL_TIME, NOW_MS)
      .map((row) => row.trace_id),
    ['trace-model'],
  );
  assert.deepEqual(
    filterLiveRequests([modelRequest], { provider_name: 'provider-zen' }, ALL_TIME, NOW_MS)
      .map((row) => row.trace_id),
    ['trace-model'],
  );
  assert.deepEqual(
    filterLiveRequests([modelRequest], { provider_name: 'missing' }, ALL_TIME, NOW_MS),
    [],
  );
  assert.deepEqual(
    filterLiveRequests([modelRequest], { model: 'GPT-5.6' }, ALL_TIME, NOW_MS)
      .map((row) => row.trace_id),
    ['trace-model'],
  );
  assert.deepEqual(
    filterLiveRequests(
      [makeLive({ requested_model: null, upstream_model: 'claude-sonnet' })],
      { model: 'sonnet' },
      ALL_TIME,
      NOW_MS,
    ).length,
    1,
  );
  assert.deepEqual(
    filterLiveRequests([modelRequest], { model: 'claude' }, ALL_TIME, NOW_MS),
    [],
  );
});

test('filterLiveRequests searches source IP and API key name', () => {
  const auditRow = makeLive({
    trace_id: 'trace-audit',
    client_ip: '192.0.2.10',
    api_key_name: 'Primary Gateway Key',
  });
  const otherRow = makeLive({ trace_id: 'trace-other' });
  const liveRows = [auditRow, otherRow];

  assert.deepEqual(
    filterLiveRequests(liveRows, { search: '192.0.2' }, ALL_TIME, NOW_MS)
      .map((row) => row.trace_id),
    ['trace-audit'],
  );
  assert.deepEqual(
    filterLiveRequests(liveRows, { search: '  primary gateway ' }, ALL_TIME, NOW_MS)
      .map((row) => row.trace_id),
    ['trace-audit'],
  );
  assert.deepEqual(
    filterLiveRequests(liveRows, { search: '203.0.113.77' }, ALL_TIME, NOW_MS),
    [],
  );
});

test('mergeLiveAndLoggedRequests only prepends live rows on page 1', () => {
  const liveRows = [makeLive({ trace_id: 'trace-live', started_at_ms: NOW_MS - 1_000 })];
  const loggedRows = [makeLogged('trace-logged')];

  const pageTwo = mergeLiveAndLoggedRequests(liveRows, loggedRows, 2);
  assert.deepEqual(pageTwo.map((row) => row.trace_id), ['trace-logged']);
  assert.equal(pageTwo[0].kind, 'logged');

  const pageOne = mergeLiveAndLoggedRequests(liveRows, loggedRows, 1);
  assert.deepEqual(pageOne.map((row) => row.trace_id), ['trace-live', 'trace-logged']);
  assert.equal(pageOne[0].kind, 'live');
  assert.equal(pageOne[1].kind, 'logged');
});

test('mergeLiveAndLoggedRequests sorts live rows and drops trace ids already logged', () => {
  const liveRows = [
    makeLive({ trace_id: 'trace-old', started_at_ms: NOW_MS - 9_000 }),
    makeLive({ trace_id: 'trace-new', started_at_ms: NOW_MS - 1_000 }),
    makeLive({ trace_id: 'trace-logged', started_at_ms: NOW_MS - 5_000 }),
  ];
  const loggedRows = [makeLogged('trace-logged')];

  const merged = mergeLiveAndLoggedRequests(liveRows, loggedRows, 1);
  assert.deepEqual(
    merged.map((row) => row.trace_id),
    ['trace-new', 'trace-old', 'trace-logged'],
  );
});

test('formatLiveElapsedDuration ticks in seconds and minutes', () => {
  const start = NOW_MS - 10_000;

  assert.equal(formatLiveElapsedDuration(start, start + 300), '1s');
  assert.equal(formatLiveElapsedDuration(start, start + 1_500), '1s');
  assert.equal(formatLiveElapsedDuration(start, start + 59_999), '59s');
  assert.equal(formatLiveElapsedDuration(start, start + 60_000), '1m 0s');
  assert.equal(formatLiveElapsedDuration(start, start + 125_000), '2m 5s');
  assert.equal(formatLiveElapsedDuration(Number.NaN, NOW_MS), '-');
});

test('live phase helpers map every phase to literal i18n keys', () => {
  assert.deepEqual(
    ['connecting', 'waiting', 'streaming', 'retrying'].map((phase) =>
      gatewayLivePhaseLabelKey(phase as never)),
    [
      'gateway.page.requests.livePhase.connecting',
      'gateway.page.requests.livePhase.waiting',
      'gateway.page.requests.livePhase.streaming',
      'gateway.page.requests.livePhase.retrying',
    ],
  );
  assert.deepEqual(
    ['connecting', 'waiting', 'streaming', 'retrying'].map((phase) =>
      gatewayLivePhaseHintKey(phase as never)),
    [
      'gateway.page.requests.livePhaseHint.connecting',
      'gateway.page.requests.livePhaseHint.waiting',
      'gateway.page.requests.livePhaseHint.streaming',
      'gateway.page.requests.livePhaseHint.retrying',
    ],
  );
});

test('parseSessionSyncIntervalSecs accepts presets, suffixed input and clamps', () => {
  assert.equal(parseSessionSyncIntervalSecs('15', DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS), 15);
  assert.equal(parseSessionSyncIntervalSecs('30s', DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS), 30);
  assert.equal(parseSessionSyncIntervalSecs('45秒', DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS), 45);
  assert.equal(parseSessionSyncIntervalSecs(' 60 ', DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS), 60);
  assert.equal(parseSessionSyncIntervalSecs('3', DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS), SESSION_USAGE_SYNC_INTERVAL_MIN_SECS);
  assert.equal(parseSessionSyncIntervalSecs('9999', DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS), SESSION_USAGE_SYNC_INTERVAL_MAX_SECS);
  assert.equal(parseSessionSyncIntervalSecs('abc', DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS), null);
  assert.equal(parseSessionSyncIntervalSecs('-5', DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS), null);
  assert.equal(parseSessionSyncIntervalSecs('0', DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS), null);
  assert.equal(parseSessionSyncIntervalSecs('12.5', DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS), null);
  assert.equal(
    parseSessionSyncIntervalSecs('', DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS),
    DEFAULT_SESSION_USAGE_SYNC_INTERVAL_SECS,
  );
  assert.equal(parseSessionSyncIntervalSecs('', 2), SESSION_USAGE_SYNC_INTERVAL_MIN_SECS);
});
