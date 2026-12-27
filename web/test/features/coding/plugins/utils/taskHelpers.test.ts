/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type { TFunction } from 'i18next';

import type {
  InstalledPluginRecord,
  PluginTaskFieldDef,
  PluginTaskScript,
  PluginTaskView,
} from '../../../../../services/pluginsApi.ts';
import {
  TASK_CRON_PRESETS,
  TASK_TIMEZONE_PRESETS,
  defaultValuesForFields,
  filterScheduledTasks,
  filterTaskScripts,
  formatTaskDuration,
  formatTaskScheduleSummary,
  formatTaskTimestamp,
  isFieldVisible,
  nonSecretTaskValues,
  resolveTaskFieldsAndActions,
  selectTaskRowStatusChips,
  taskHasSecretFields,
  taskRunnerLabel,
  taskSourceLabel,
  taskStatusLabel,
  taskTimezoneOptions,
  taskTriggerLabel,
  validateDeclarativeFields,
} from '../../../../../features/coding/plugins/utils/taskHelpers.ts';

interface TranslateOptions {
  [key: string]: unknown;
}

const fakeT = ((key: string, options?: TranslateOptions) => (
  options ? `${key}:${JSON.stringify(options)}` : key
)) as unknown as TFunction;

const field = (overrides: Partial<PluginTaskFieldDef>): PluginTaskFieldDef => ({
  key: 'value',
  label: 'Value',
  type: 'text',
  ...overrides,
});

const makeTask = (overrides: Partial<PluginTaskView>): PluginTaskView => ({
  id: 'task-1',
  source: 'script',
  runner: 'sandbox',
  pluginId: null,
  pluginTaskId: null,
  scriptId: 'demo',
  entry: null,
  tabId: null,
  name: 'Demo task',
  description: '',
  schedule: { kind: 'cron', expr: '0 9 * * *' },
  timeoutSecs: 60,
  enabled: true,
  notifyAllowed: true,
  domains: [],
  values: {},
  savedSecrets: {},
  statusSummary: {},
  lastRunAt: null,
  nextRunAt: null,
  lastStatus: null,
  lastDurationMs: null,
  lastMessage: null,
  lastError: null,
  createdAt: 0,
  updatedAt: 0,
  ...overrides,
});

const demoScript: PluginTaskScript = {
  id: 'demo',
  name: 'Demo script',
  version: '1.0.0',
  enabled: true,
  defaultSchedule: { kind: 'cron', expr: '0 9 * * *' },
  fields: [field({ key: 'account', required: true })],
  actions: [{ id: 'login', label: 'Login', placement: 'footer', variant: 'default' }],
  statusFields: [{ key: 'balance', label: 'Balance' }],
};

const manifestPlugin = {
  id: 'plugin-a',
  spec: 'pkg-a',
  packageName: 'pkg-a',
  displayName: 'Plugin A',
  version: '1.0.0',
  kind: 'extension',
  enabled: true,
  sourceType: 'npm',
  localPath: '',
  middlewareEntry: '',
  hasProviderEntry: false,
  providers: [],
  options: {},
  summary: {},
  icon: '',
  installedAt: '',
  updatedAt: '',
  tasks: [{
    id: 'checkin',
    title: 'Check in',
    titles: {},
    description: '',
    runner: 'sandbox',
    entry: 'tasks/checkin.js',
    defaultSchedule: { kind: 'interval', minutes: 30 },
    defaultEnabled: true,
    timeoutSecs: 60,
    fields: [field({ key: 'cookie', required: true, secret: true })],
    actions: [{ id: 'refresh', label: 'Refresh', placement: 'footer', variant: 'outline' }],
    statusFields: [{ key: 'state', label: 'State' }],
  }],
} as InstalledPluginRecord;

test('TASK_CRON_PRESETS exposes the documented presets', () => {
  const expressions = TASK_CRON_PRESETS.map((preset) => preset.expr);
  assert.deepEqual(expressions, [
    '0 9 * * *',
    '5 0 * * *',
    '0 * * * *',
    '*/30 * * * *',
    '0 9 * * 1',
  ]);
});

test('defaultValuesForFields seeds controls and skips secret defaults', () => {
  const values = defaultValuesForFields([
    field({ key: 'plain', defaultValue: 'hello' }),
    field({ key: 'password', type: 'password', secret: true, defaultValue: 'secret' }),
    field({ key: 'enabled', type: 'switch' }),
    field({ key: 'tags', type: 'multiselect' }),
    field({
      key: 'mode',
      type: 'segmented',
      options: [{ value: 'fast', label: 'Fast' }, { value: 'slow', label: 'Slow' }],
    }),
  ]);
  assert.deepEqual(values, {
    plain: 'hello',
    enabled: false,
    tags: [],
    mode: 'fast',
  });
});

test('isFieldVisible follows when.equals and compares string values', () => {
  const conditional = field({
    key: 'webhook',
    when: { key: 'mode', equals: 'webhook' },
  });
  assert.equal(isFieldVisible(conditional, { mode: 'webhook' }), true);
  assert.equal(isFieldVisible(conditional, { mode: 'desktop' }), false);
  assert.equal(isFieldVisible(field({ key: 'plain' }), {}), true);
});

test('validateDeclarativeFields checks visible required fields only', () => {
  const fields = [
    field({ key: 'account', required: true }),
    field({ key: 'password', type: 'password', secret: true, required: true }),
    field({ key: 'amount', type: 'number', required: true }),
    field({ key: 'enabled', type: 'switch' }),
    field({ key: 'tags', type: 'multiselect', required: true }),
    field({
      key: 'webhook',
      required: true,
      when: { key: 'source', equals: 'webhook' },
    }),
  ];

  assert.deepEqual(
    validateDeclarativeFields(
      fields,
      { account: 'alice', amount: 0, enabled: false, tags: [], source: 'desktop' },
      {},
    ),
    ['password', 'tags'],
  );

  assert.deepEqual(
    validateDeclarativeFields(
      fields,
      {
        account: 'alice',
        password: 'typed',
        amount: 0,
        enabled: false,
        tags: ['x'],
        source: 'webhook',
        webhook: 'https://example.com/hook',
      },
      {},
    ),
    [],
  );

  assert.deepEqual(
    validateDeclarativeFields(
      fields,
      { account: 'alice', amount: 0, enabled: false, tags: ['x'], source: 'desktop' },
      { password: true },
    ),
    [],
  );
});

test('formatTaskScheduleSummary recognizes daily, hourly and interval schedules', () => {
  assert.equal(
    formatTaskScheduleSummary({ kind: 'cron', expr: '5 0 * * *' }, fakeT),
    'plugins.tasks.schedule.dailyAt:{"time":"00:05"}',
  );
  assert.equal(
    formatTaskScheduleSummary({ kind: 'cron', expr: '0 * * * *' }, fakeT),
    'plugins.tasks.schedule.hourly',
  );
  assert.equal(
    formatTaskScheduleSummary({ kind: 'cron', expr: '*/30 * * * *' }, fakeT),
    'plugins.tasks.schedule.everyMinutes:{"minutes":30}',
  );
  assert.equal(
    formatTaskScheduleSummary({ kind: 'interval', minutes: 45 }, fakeT),
    'plugins.tasks.schedule.intervalSummary:{"minutes":45}',
  );
  assert.equal(
    formatTaskScheduleSummary({ kind: 'cron', expr: '0 9 * * 1' }, fakeT),
    'plugins.tasks.schedule.cronSummary:{"expr":"0 9 * * 1"}',
  );
  assert.equal(
    formatTaskScheduleSummary({ kind: 'cron', expr: '90 9 * * *' }, fakeT),
    'plugins.tasks.schedule.cronSummary:{"expr":"90 9 * * *"}',
  );
});

test('formatTaskScheduleSummary appends an explicit cron timezone only when present', () => {
  const daily = 'plugins.tasks.schedule.dailyAt:{"time":"09:00"}';
  assert.equal(
    formatTaskScheduleSummary(
      { kind: 'cron', expr: '0 9 * * *', timezone: 'Asia/Shanghai' },
      fakeT,
    ),
    `plugins.tasks.schedule.withTimezone:${JSON.stringify({ summary: daily, timezone: 'Asia/Shanghai' })}`,
  );
  assert.equal(
    formatTaskScheduleSummary({ kind: 'cron', expr: '0 9 * * *', timezone: '   ' }, fakeT),
    daily,
  );
  assert.equal(
    formatTaskScheduleSummary({ kind: 'cron', expr: '0 9 * * *', timezone: null }, fakeT),
    daily,
  );
});

test('formatTaskScheduleSummary appends positive jitter and ignores zero or missing values', () => {
  const daily = 'plugins.tasks.schedule.dailyAt:{"time":"09:00"}';
  const jitteredDaily = `plugins.tasks.schedule.withJitter:${JSON.stringify({
    summary: daily,
    minutes: 5,
  })}`;
  assert.equal(
    formatTaskScheduleSummary({ kind: 'cron', expr: '0 9 * * *' }, fakeT, 5),
    jitteredDaily,
  );
  assert.equal(
    formatTaskScheduleSummary({ kind: 'cron', expr: '0 9 * * *' }, fakeT, 0),
    daily,
  );
  assert.equal(
    formatTaskScheduleSummary({ kind: 'cron', expr: '0 9 * * *' }, fakeT, -10),
    daily,
  );
  assert.equal(
    formatTaskScheduleSummary({ kind: 'cron', expr: '0 9 * * *' }, fakeT),
    daily,
  );

  const zoned = `plugins.tasks.schedule.withTimezone:${JSON.stringify({
    summary: daily,
    timezone: 'Asia/Shanghai',
  })}`;
  assert.equal(
    formatTaskScheduleSummary(
      { kind: 'cron', expr: '0 9 * * *', timezone: 'Asia/Shanghai' },
      fakeT,
      10,
    ),
    `plugins.tasks.schedule.withJitter:${JSON.stringify({ summary: zoned, minutes: 10 })}`,
  );

  const interval = 'plugins.tasks.schedule.intervalSummary:{"minutes":45}';
  assert.equal(
    formatTaskScheduleSummary({ kind: 'interval', minutes: 45 }, fakeT, 3),
    `plugins.tasks.schedule.withJitter:${JSON.stringify({ summary: interval, minutes: 3 })}`,
  );
});

test('TASK_TIMEZONE_PRESETS and taskTimezoneOptions keep custom zones selectable', () => {
  assert.deepEqual(TASK_TIMEZONE_PRESETS, [
    'Asia/Shanghai',
    'UTC',
    'Asia/Tokyo',
    'Asia/Singapore',
    'Asia/Hong_Kong',
    'America/New_York',
    'America/Los_Angeles',
    'Europe/London',
  ]);
  assert.deepEqual(taskTimezoneOptions(null), TASK_TIMEZONE_PRESETS);
  assert.deepEqual(taskTimezoneOptions('  '), TASK_TIMEZONE_PRESETS);
  assert.deepEqual(taskTimezoneOptions('Asia/Shanghai'), TASK_TIMEZONE_PRESETS);
  assert.deepEqual(taskTimezoneOptions(' Europe/Paris '), [
    'Europe/Paris',
    ...TASK_TIMEZONE_PRESETS,
  ]);
  const options = taskTimezoneOptions(null);
  options.push('Mutated/Zone');
  assert.equal(TASK_TIMEZONE_PRESETS.includes('Mutated/Zone'), false);
});

test('secret field helpers detect secrets and strip them from task preview values', () => {
  const fields = [
    field({ key: 'account' }),
    field({ key: 'password', type: 'password', secret: true }),
    field({ key: 'cookie', secret: true }),
    field({ key: 'mode', type: 'select' }),
  ];
  assert.equal(taskHasSecretFields(fields), true);
  assert.equal(taskHasSecretFields([field({ key: 'plain' })]), false);
  assert.deepEqual(
    nonSecretTaskValues(fields, {
      account: 'alice',
      password: 'secret-password',
      cookie: 'session=abc',
      mode: 'fast',
    }),
    { account: 'alice', mode: 'fast' },
  );
  assert.deepEqual(nonSecretTaskValues(fields, null), {});
  assert.deepEqual(nonSecretTaskValues(fields, undefined), {});
});

test('formatTaskDuration uses compact stable units', () => {
  assert.equal(formatTaskDuration(420), '420 ms');
  assert.equal(formatTaskDuration(1200), '1.2 s');
  assert.equal(formatTaskDuration(65_000), '1m 5s');
  assert.equal(formatTaskDuration(3_660_000), '1h 1m');
  assert.equal(formatTaskDuration(null), '—');
});

test('formatTaskTimestamp handles missing and invalid values', () => {
  assert.equal(formatTaskTimestamp(null), '');
  assert.equal(formatTaskTimestamp(Number.NaN), '');
  assert.notEqual(formatTaskTimestamp(1_780_000_000_000, 'en-US'), '');
});

test('formatTaskTimestamp formats in the requested time zone and falls back on invalid zones', () => {
  const timestamp = 1_780_000_000_000;
  const utc = formatTaskTimestamp(timestamp, 'en-US', 'UTC');
  const shanghai = formatTaskTimestamp(timestamp, 'en-US', 'Asia/Shanghai');
  assert.notEqual(utc, '');
  assert.notEqual(shanghai, '');
  assert.notEqual(utc, shanghai);
  assert.notEqual(formatTaskTimestamp(timestamp, 'en-US', 'Not/A_Real_Zone'), '');
});

test('filterScheduledTasks matches query, source and status', () => {
  const tasks = [
    makeTask({ id: 'a', name: 'Daily check-in', scriptId: 'demo' }),
    makeTask({
      id: 'b',
      name: 'Broken sync',
      source: 'manifest',
      pluginId: 'plugin-a',
      lastStatus: 'failed',
      enabled: false,
    }),
    makeTask({ id: 'c', name: 'Page watcher', source: 'dynamic', lastStatus: 'running' }),
  ];

  assert.deepEqual(
    filterScheduledTasks(tasks, 'check', 'all', 'all').map((task) => task.id),
    ['a'],
  );
  assert.deepEqual(
    filterScheduledTasks(tasks, '', 'manifest', 'all').map((task) => task.id),
    ['b'],
  );
  assert.deepEqual(
    filterScheduledTasks(tasks, '', 'all', 'enabled').map((task) => task.id),
    ['a', 'c'],
  );
  assert.deepEqual(
    filterScheduledTasks(tasks, '', 'all', 'running').map((task) => task.id),
    ['c'],
  );
  assert.deepEqual(
    filterScheduledTasks(tasks, '', 'all', 'error').map((task) => task.id),
    ['b'],
  );
});

test('filterTaskScripts searches ids, names and declared domains', () => {
  const scripts = [
    demoScript,
    {
      ...demoScript,
      id: 'weather',
      name: 'Weather watch',
      domains: ['api.weather.com'],
    },
  ];
  assert.deepEqual(filterTaskScripts(scripts, 'demo').map((script) => script.id), ['demo']);
  assert.deepEqual(filterTaskScripts(scripts, 'weather.com').map((script) => script.id), ['weather']);
  assert.equal(filterTaskScripts(scripts, '').length, 2);
});

test('resolveTaskFieldsAndActions resolves scripts, manifest tasks and dynamic tasks', () => {
  const scripted = resolveTaskFieldsAndActions(
    makeTask({ source: 'script', scriptId: 'demo' }),
    [demoScript],
    [],
  );
  assert.equal(scripted.script?.id, 'demo');
  assert.equal(scripted.fields[0].key, 'account');
  assert.equal(scripted.actions[0].id, 'login');
  assert.equal(scripted.statusFields[0].key, 'balance');

  const manifest = resolveTaskFieldsAndActions(
    makeTask({
      source: 'manifest',
      scriptId: null,
      pluginId: 'plugin-a',
      pluginTaskId: 'checkin',
    }),
    [],
    [manifestPlugin],
  );
  assert.equal(manifest.plugin?.id, 'plugin-a');
  assert.equal(manifest.fields[0].key, 'cookie');
  assert.equal(manifest.actions[0].id, 'refresh');
  assert.equal(manifest.statusFields[0].key, 'state');

  const dynamic = resolveTaskFieldsAndActions(
    makeTask({ source: 'dynamic', scriptId: null, pluginId: 'missing' }),
    [],
    [],
  );
  assert.deepEqual(dynamic.fields, []);
  assert.equal(dynamic.plugin, null);

  const missingScript = resolveTaskFieldsAndActions(
    makeTask({ source: 'script', scriptId: 'gone' }),
    [],
    [],
  );
  assert.equal(missingScript.script, null);
  assert.deepEqual(missingScript.fields, []);
});

test('selectTaskRowStatusChips drops duplicates of the displayed last-run message', () => {
  const statusFields = [
    { key: 'result', label: '最近结果' },
    { key: 'executedAt', label: '最近执行' },
    { key: 'balance', label: '余额' },
  ];
  const chips = selectTaskRowStatusChips(
    statusFields,
    {
      result: '  今日已签到  ',
      executedAt: '2026-12-27 08:00',
      balance: '120 积分',
    },
    ' 今日已签到 ',
  );
  assert.deepEqual(chips, [
    { key: 'executedAt', label: '最近执行', value: '2026-12-27 08:00' },
    { key: 'balance', label: '余额', value: '120 积分' },
  ]);

  const errorChips = selectTaskRowStatusChips(
    statusFields,
    {
      result: '请求超时',
      executedAt: '2026-12-27 08:00',
    },
    '请求超时',
  );
  assert.deepEqual(errorChips, [
    { key: 'executedAt', label: '最近执行', value: '2026-12-27 08:00' },
  ]);
});

test('selectTaskRowStatusChips returns no chips when every value duplicates the last message', () => {
  assert.deepEqual(
    selectTaskRowStatusChips(
      [
        { key: 'result', label: '最近结果' },
        { key: 'empty', label: '空值' },
      ],
      { result: '今日已签到', empty: '   ' },
      '今日已签到',
    ),
    [],
  );
  assert.deepEqual(
    selectTaskRowStatusChips([], { result: '今日已签到' }, '今日已签到'),
    [],
  );
});

test('selectTaskRowStatusChips falls back to Object.entries and applies the limit', () => {
  const statusSummary = {
    result: '今日已签到',
    executedAt: '2026-12-27 08:00',
    balance: '120 积分',
    streak: '连续 5 天',
  };
  assert.deepEqual(
    selectTaskRowStatusChips(
      [{ key: 'missing', label: '未命中' }],
      statusSummary,
      '今日已签到',
    ),
    [
      { key: 'executedAt', label: 'executedAt', value: '2026-12-27 08:00' },
      { key: 'balance', label: 'balance', value: '120 积分' },
      { key: 'streak', label: 'streak', value: '连续 5 天' },
    ],
  );
  assert.deepEqual(
    selectTaskRowStatusChips(
      [],
      statusSummary,
      '今日已签到',
      2,
    ),
    [
      { key: 'executedAt', label: 'executedAt', value: '2026-12-27 08:00' },
      { key: 'balance', label: 'balance', value: '120 积分' },
    ],
  );
  assert.deepEqual(
    selectTaskRowStatusChips(
      [],
      statusSummary,
      '今日已签到',
      0,
    ),
    [],
  );
});

test('label helpers use literal translation keys', () => {
  assert.equal(taskSourceLabel('script', fakeT), 'plugins.tasks.source.script');
  assert.equal(taskSourceLabel('manifest', fakeT), 'plugins.tasks.source.manifest');
  assert.equal(taskSourceLabel('dynamic', fakeT), 'plugins.tasks.source.dynamic');
  assert.equal(taskRunnerLabel('sandbox', fakeT), 'plugins.tasks.runner.sandbox');
  assert.equal(taskRunnerLabel('host', fakeT), 'plugins.tasks.runner.host');
  assert.equal(taskRunnerLabel('event', fakeT), 'plugins.tasks.runner.event');
  assert.equal(taskStatusLabel('failed', fakeT), 'plugins.tasks.status.failed');
  assert.equal(taskStatusLabel(null, fakeT), 'plugins.tasks.status.never');
  assert.equal(taskTriggerLabel('action', fakeT), 'plugins.tasks.trigger.action');
  assert.equal(taskTriggerLabel('custom', fakeT), 'custom');
});
