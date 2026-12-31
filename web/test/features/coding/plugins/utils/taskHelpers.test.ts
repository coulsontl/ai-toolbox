/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type { TFunction } from 'i18next';

import type {
  InstalledPluginRecord,
  PluginTaskBrowserCaptureConfig,
  PluginTaskFieldDef,
  PluginTaskManifest,
  PluginTaskScript,
  PluginTaskView,
} from '../../../../../services/pluginsApi.ts';
import type {
  ProxyProfile,
  ProxySelection,
} from '../../../../../services/proxyPoolApi.ts';
import {
  MASKED_SECRET_DISPLAY,
  TASK_CRON_PRESETS,
  TASK_INSTANCES_COLUMN_DEFS,
  TASK_INSTANCES_COLUMN_SPECS,
  TASK_SCRIPTS_COLUMN_DEFS,
  TASK_SCRIPTS_COLUMN_SPECS,
  TASK_TIMEZONE_PRESETS,
  buildTaskInstancesTableGridLayout,
  buildTaskProxySelectionPayload,
  buildTaskScriptsTableGridLayout,
  canDeletePluginTask,
  collectManifestTaskTemplates,
  collectTemplateScriptItems,
  countManifestTaskInstances,
  defaultValuesForFields,
  filterManifestTaskTemplates,
  filterScheduledTasks,
  filterTaskScripts,
  formatTaskDuration,
  formatTaskProxyBadge,
  formatTaskScheduleSummary,
  formatTaskTimestamp,
  isFieldVisible,
  isMaskedSecretDisplay,
  isSavedUnmodifiedTaskSecret,
  isSubmitableTaskSecretValue,
  isTaskProxySelectionEqual,
  isTaskProxySelectionValid,
  isTaskSecretField,
  manifestTaskItemKey,
  nonSecretTaskValues,
  normalizeTaskListSortMode,
  normalizeTaskProxySelection,
  resolveManifestTaskTitle,
  resolveMaskedSecretInput,
  resolveTaskBrowserEntryUrl,
  resolveTaskFieldsAndActions,
  resolveTaskSecretFieldState,
  scriptTaskItemKey,
  selectTaskRowStatusChips,
  sortTaskInstances,
  taskHasAction,
  taskHasSecretFields,
  taskRunnerLabel,
  taskSourceLabel,
  taskStatusLabel,
  taskSupportsBrowserCapture,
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

test('defaultValuesForFields skips password defaults even without an explicit secret flag', () => {
  assert.deepEqual(
    defaultValuesForFields([
      field({ key: 'pin', type: 'password', defaultValue: '1234' }),
      field({ key: 'name', defaultValue: 'alice' }),
    ]),
    { name: 'alice' },
  );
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

test('validateDeclarativeFields recognises password fields as saved secrets without an explicit secret flag', () => {
  const fields = [
    field({ key: 'pin', type: 'password', required: true }),
    field({ key: 'note', required: true }),
  ];
  assert.deepEqual(validateDeclarativeFields(fields, { note: 'ok' }, {}), ['pin']);
  assert.deepEqual(validateDeclarativeFields(fields, { note: 'ok' }, { pin: true }), []);
  assert.deepEqual(validateDeclarativeFields(fields, { note: 'ok', pin: '1234' }, {}), []);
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

test('canDeletePluginTask always allows script and dynamic tasks', () => {
  const scriptTask = makeTask({ id: 'script-1', source: 'script' });
  const dynamicTask = makeTask({
    id: 'dynamic-1',
    source: 'dynamic',
    scriptId: null,
    pluginId: 'plugin-a',
  });
  const tasks = [scriptTask, dynamicTask];
  assert.equal(canDeletePluginTask(scriptTask, tasks), true);
  assert.equal(canDeletePluginTask(dynamicTask, tasks), true);
});

test('canDeletePluginTask allows deleting the last manifest instance', () => {
  const manifestTask = makeTask({
    id: 'manifest-1',
    source: 'manifest',
    scriptId: null,
    pluginId: 'plugin-a',
    pluginTaskId: 'checkin',
  });
  assert.equal(canDeletePluginTask(manifestTask, [manifestTask]), true);
});

test('canDeletePluginTask allows deleting duplicated manifest instances', () => {
  const original = makeTask({
    id: 'manifest-1',
    source: 'manifest',
    scriptId: null,
    pluginId: 'plugin-a',
    pluginTaskId: 'checkin',
  });
  const copy = makeTask({
    ...original,
    id: 'manifest-2',
    name: 'Check in (copy)',
  });
  const tasks = [original, copy];
  assert.equal(canDeletePluginTask(original, tasks), true);
  assert.equal(canDeletePluginTask(copy, tasks), true);
});

test('canDeletePluginTask allows every manifest instance regardless of siblings', () => {
  const target = makeTask({
    id: 'manifest-1',
    source: 'manifest',
    scriptId: null,
    pluginId: 'plugin-a',
    pluginTaskId: 'checkin',
  });
  const otherPlugin = makeTask({
    ...target,
    id: 'manifest-other-plugin',
    pluginId: 'plugin-b',
  });
  const otherTask = makeTask({
    ...target,
    id: 'manifest-other-task',
    pluginTaskId: 'other',
  });
  const scriptTask = makeTask({ id: 'script-1', source: 'script' });
  const tasks = [target, otherPlugin, otherTask, scriptTask];
  assert.equal(canDeletePluginTask(target, tasks), true);
  assert.equal(canDeletePluginTask(otherPlugin, tasks), true);
  assert.equal(canDeletePluginTask(otherTask, tasks), true);
});

test('canDeletePluginTask allows deleting orphan manifest records missing ids', () => {
  const missingPluginId = makeTask({
    id: 'orphan-1',
    source: 'manifest',
    scriptId: null,
    pluginId: null,
    pluginTaskId: 'checkin',
  });
  const missingPluginTaskId = makeTask({
    id: 'orphan-2',
    source: 'manifest',
    scriptId: null,
    pluginId: 'plugin-a',
    pluginTaskId: null,
  });
  const blankIds = makeTask({
    id: 'orphan-3',
    source: 'manifest',
    scriptId: null,
    pluginId: '   ',
    pluginTaskId: '   ',
  });
  const tasks = [missingPluginId, missingPluginTaskId, blankIds];
  assert.equal(canDeletePluginTask(missingPluginId, tasks), true);
  assert.equal(canDeletePluginTask(missingPluginTaskId, tasks), true);
  assert.equal(canDeletePluginTask(blankIds, tasks), true);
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

test('resolveTaskFieldsAndActions resolves browserCapture and action helpers', () => {
  const capture = {
    urlField: 'baseUrl',
    entryPath: '/console',
    localStorageKeys: ['user'],
    onCaptureAction: 'sync_browser_session',
  };
  const scriptWithCapture: PluginTaskScript = {
    ...demoScript,
    browserCapture: capture,
    actions: [
      ...(demoScript.actions ?? []),
      { id: 'check_status', label: 'Check status', placement: 'footer', variant: 'outline' },
    ],
  };
  const manifestTaskWithCapture: PluginTaskManifest = {
    ...makeManifestTask(),
    browserCapture: capture,
  };
  const pluginWithCapture = makePluginWithTasks('plugin-capture', {
    tasks: [manifestTaskWithCapture],
  });

  const scriptTask = makeTask({ id: 'script-capture', source: 'script', scriptId: 'demo' });
  const resolvedScript = resolveTaskFieldsAndActions(scriptTask, [scriptWithCapture], []);
  assert.deepEqual(resolvedScript.browserCapture, capture);
  assert.equal(taskSupportsBrowserCapture(scriptTask, [scriptWithCapture], []), true);
  assert.equal(
    taskHasAction(scriptTask, 'check_status', [scriptWithCapture], []),
    true,
  );
  assert.equal(taskHasAction(scriptTask, 'missing_action', [scriptWithCapture], []), false);

  const manifestTask = makeTask({
    id: 'manifest-capture',
    source: 'manifest',
    scriptId: null,
    pluginId: 'plugin-capture',
    pluginTaskId: 'checkin',
  });
  const resolvedManifest = resolveTaskFieldsAndActions(
    manifestTask,
    [],
    [pluginWithCapture],
  );
  assert.deepEqual(resolvedManifest.browserCapture, capture);
  assert.equal(taskSupportsBrowserCapture(manifestTask, [], [pluginWithCapture]), true);
  assert.equal(
    taskHasAction(manifestTask, 'check_status', [], [pluginWithCapture]),
    false,
  );

  const dynamicTask = makeTask({
    id: 'dynamic-capture',
    source: 'dynamic',
    scriptId: null,
    pluginId: 'plugin-capture',
  });
  const resolvedDynamic = resolveTaskFieldsAndActions(
    dynamicTask,
    [scriptWithCapture],
    [pluginWithCapture],
  );
  assert.equal(resolvedDynamic.browserCapture, null);
  assert.equal(taskSupportsBrowserCapture(dynamicTask, [scriptWithCapture], [pluginWithCapture]), false);
  assert.equal(taskHasAction(dynamicTask, 'check_status', [scriptWithCapture], [pluginWithCapture]), false);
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

const makeManifestTask = (
  overrides: Partial<PluginTaskManifest> = {},
): PluginTaskManifest => ({
  id: 'checkin',
  title: 'Check in',
  titles: {},
  description: '',
  runner: 'sandbox',
  entry: 'tasks/checkin.js',
  defaultSchedule: { kind: 'cron', expr: '0 9 * * *' },
  defaultEnabled: true,
  timeoutSecs: 60,
  fields: [],
  actions: [],
  statusFields: [],
  ...overrides,
});

const makePluginWithTasks = (
  id: string,
  overrides: Partial<InstalledPluginRecord> = {},
): InstalledPluginRecord => ({
  ...manifestPlugin,
  id,
  tasks: [makeManifestTask()],
  ...overrides,
});

test('collectManifestTaskTemplates only includes enabled plugins with tasks', () => {
  const disabledPlugin = makePluginWithTasks('disabled-plugin', { enabled: false });
  const emptyTasksPlugin = makePluginWithTasks('empty-tasks-plugin', { tasks: [] });
  const missingTasksPlugin = makePluginWithTasks('missing-tasks-plugin', { tasks: undefined });
  const enabledPlugin = makePluginWithTasks('enabled-plugin', {
    tasks: [
      makeManifestTask({ id: 'checkin', title: 'Check in' }),
      makeManifestTask({ id: 'refresh', title: 'Refresh' }),
    ],
  });

  const templates = collectManifestTaskTemplates([
    disabledPlugin,
    emptyTasksPlugin,
    missingTasksPlugin,
    enabledPlugin,
  ]);

  assert.deepEqual(
    templates.map((template) => template.key),
    ['enabled-plugin:checkin', 'enabled-plugin:refresh'],
  );
  assert.equal(templates[0].plugin.id, 'enabled-plugin');
  assert.equal(templates[0].manifestTask.id, 'checkin');
  assert.equal(templates[0].title, 'Check in');
  assert.equal(templates[1].title, 'Refresh');
});

test('collectManifestTaskTemplates resolves localized titles by language prefix', () => {
  const plugin = makePluginWithTasks('localized-plugin', {
    tasks: [makeManifestTask({
      id: 'checkin',
      title: 'Default title',
      titles: { zh: '默认标题', en: 'English title' },
    })],
  });

  assert.equal(collectManifestTaskTemplates([plugin], 'zh-CN')[0].title, '默认标题');
  assert.equal(collectManifestTaskTemplates([plugin], 'zh')[0].title, '默认标题');
  assert.equal(collectManifestTaskTemplates([plugin], 'en-US')[0].title, 'English title');
  assert.equal(collectManifestTaskTemplates([plugin], 'fr-FR')[0].title, 'Default title');
});

test('resolveManifestTaskTitle falls back to title then id', () => {
  const withEmptyTitles = makeManifestTask({ title: 'Fallback title', titles: {} });
  assert.equal(resolveManifestTaskTitle(withEmptyTitles, 'zh-CN'), 'Fallback title');

  const withBlankLocalized = makeManifestTask({
    title: 'Fallback title',
    titles: { zh: '', en: '' },
  });
  assert.equal(resolveManifestTaskTitle(withBlankLocalized, 'en-US'), 'Fallback title');

  const withBlankTitle = makeManifestTask({ id: 'checkin', title: '', titles: {} });
  assert.equal(resolveManifestTaskTitle(withBlankTitle, 'zh-CN'), 'checkin');

  const withoutTitlesMap = {
    ...makeManifestTask({ title: 'No titles map' }),
    titles: undefined,
  } as unknown as PluginTaskManifest;
  assert.equal(resolveManifestTaskTitle(withoutTitlesMap, 'zh-CN'), 'No titles map');
});

const templatePlugin = makePluginWithTasks('template-plugin', {
  displayName: 'Template Plugin',
  packageName: '@scope/template-plugin',
  tasks: [
    makeManifestTask({
      id: 'checkin',
      title: 'Daily Checkin',
      description: 'Sign in every morning',
    }),
    makeManifestTask({
      id: 'sync',
      title: 'Sync Data',
      description: '',
    }),
  ],
});

test('filterManifestTaskTemplates returns the original array for an empty or blank query', () => {
  const templates = collectManifestTaskTemplates([templatePlugin], 'en-US');
  assert.equal(templates.length, 2);
  assert.equal(filterManifestTaskTemplates(templates, ''), templates);
  assert.equal(filterManifestTaskTemplates(templates, '   '), templates);
});

test('filterManifestTaskTemplates matches title, task id, description, plugin display name, package and id', () => {
  const templates = collectManifestTaskTemplates([templatePlugin], 'en-US');
  const keysFor = (query: string) => filterManifestTaskTemplates(templates, query)
    .map((template) => template.key);

  assert.deepEqual(keysFor('daily checkin'), ['template-plugin:checkin']);
  assert.deepEqual(keysFor('CHECKIN'), ['template-plugin:checkin']);
  assert.deepEqual(keysFor('  sync  '), ['template-plugin:sync']);
  assert.deepEqual(keysFor('every morning'), ['template-plugin:checkin']);
  assert.deepEqual(keysFor('template plugin'), ['template-plugin:checkin', 'template-plugin:sync']);
  assert.deepEqual(keysFor('@scope/template'), ['template-plugin:checkin', 'template-plugin:sync']);
  assert.deepEqual(keysFor('TEMPLATE-PLUGIN'), ['template-plugin:checkin', 'template-plugin:sync']);
});

test('filterManifestTaskTemplates returns no templates when nothing matches', () => {
  const templates = collectManifestTaskTemplates([templatePlugin], 'en-US');
  assert.deepEqual(filterManifestTaskTemplates(templates, 'no-such-template'), []);
  assert.deepEqual(filterManifestTaskTemplates([], 'anything'), []);
});

test('countManifestTaskInstances counts only manifest instances with exact plugin and task ids', () => {
  const tasks = [
    makeTask({
      id: 'm-1',
      source: 'manifest',
      scriptId: null,
      pluginId: 'plugin-a',
      pluginTaskId: 'checkin',
    }),
    makeTask({
      id: 'm-2',
      source: 'manifest',
      scriptId: null,
      pluginId: 'plugin-a',
      pluginTaskId: 'checkin',
    }),
    makeTask({
      id: 'm-other-plugin',
      source: 'manifest',
      scriptId: null,
      pluginId: 'plugin-b',
      pluginTaskId: 'checkin',
    }),
    makeTask({
      id: 'm-other-task',
      source: 'manifest',
      scriptId: null,
      pluginId: 'plugin-a',
      pluginTaskId: 'refresh',
    }),
    makeTask({
      id: 'm-prefix-plugin',
      source: 'manifest',
      scriptId: null,
      pluginId: 'plugin-ab',
      pluginTaskId: 'checkin',
    }),
    makeTask({
      id: 's-1',
      source: 'script',
      scriptId: 'demo',
      pluginId: 'plugin-a',
      pluginTaskId: 'checkin',
    }),
    makeTask({
      id: 'd-1',
      source: 'dynamic',
      scriptId: null,
      pluginId: 'plugin-a',
      pluginTaskId: 'checkin',
    }),
    makeTask({
      id: 'null-ids',
      source: 'manifest',
      scriptId: null,
      pluginId: null,
      pluginTaskId: null,
    }),
  ];

  assert.equal(countManifestTaskInstances(tasks, 'plugin-a', 'checkin'), 2);
  assert.equal(countManifestTaskInstances(tasks, 'plugin-b', 'checkin'), 1);
  assert.equal(countManifestTaskInstances(tasks, 'plugin-a', 'refresh'), 1);
  assert.equal(countManifestTaskInstances(tasks, 'plugin-missing', 'checkin'), 0);
  assert.equal(countManifestTaskInstances(tasks, '', ''), 0);
  assert.equal(countManifestTaskInstances([], 'plugin-a', 'checkin'), 0);
});

test('normalizeTaskListSortMode keeps only custom and falls back to default', () => {
  assert.equal(normalizeTaskListSortMode('custom'), 'custom');
  assert.equal(normalizeTaskListSortMode('default'), 'default');
  assert.equal(normalizeTaskListSortMode('name_asc'), 'default');
  assert.equal(normalizeTaskListSortMode('name_desc'), 'default');
  assert.equal(normalizeTaskListSortMode(''), 'default');
  assert.equal(normalizeTaskListSortMode(' CUSTOM '), 'default');
  assert.equal(normalizeTaskListSortMode(undefined), 'default');
  assert.equal(normalizeTaskListSortMode(null), 'default');
  assert.equal(normalizeTaskListSortMode(42), 'default');
});

test('sortTaskInstances keeps default order and applies custom order with unlisted appended', () => {
  const tasks = [
    makeTask({ id: 'new-a' }),
    makeTask({ id: 'second' }),
    makeTask({ id: 'first' }),
    makeTask({ id: 'new-b' }),
  ];

  const defaultResult = sortTaskInstances(tasks, 'default', ['first', 'second']);
  assert.deepEqual(
    defaultResult.map((task) => task.id),
    ['new-a', 'second', 'first', 'new-b'],
  );
  assert.notEqual(defaultResult, tasks);

  assert.deepEqual(
    sortTaskInstances(tasks, 'custom', [' first ', 'second', 'first', 'missing'])
      .map((task) => task.id),
    ['first', 'second', 'new-a', 'new-b'],
  );
  assert.deepEqual(
    sortTaskInstances(tasks, 'name_asc', ['first']).map((task) => task.id),
    ['new-a', 'second', 'first', 'new-b'],
  );
});

test('task template and script item keys use the unified manifest:/script: format', () => {
  assert.equal(manifestTaskItemKey('plugin-a', 'checkin'), 'manifest:plugin-a:checkin');
  assert.equal(scriptTaskItemKey('demo'), 'script:demo');
});

test('collectTemplateScriptItems orders templates before scripts by default and mixes them in custom mode', () => {
  const templates = collectManifestTaskTemplates([templatePlugin], 'en-US');
  const scripts = [
    { ...demoScript, id: 'second-script', name: 'Second Script' },
    { ...demoScript, id: 'demo', name: 'Demo Script' },
  ];
  const templateKeys = templates.map(
    (template) => manifestTaskItemKey(template.plugin.id, template.manifestTask.id),
  );
  assert.deepEqual(templateKeys, [
    'manifest:template-plugin:checkin',
    'manifest:template-plugin:sync',
  ]);

  // Default mode ignores the saved custom order.
  const defaultItems = collectTemplateScriptItems(
    templates,
    scripts,
    'default',
    ['script:demo', 'manifest:template-plugin:sync'],
  );
  assert.deepEqual(defaultItems.map((item) => item.key), [
    'manifest:template-plugin:checkin',
    'manifest:template-plugin:sync',
    'script:second-script',
    'script:demo',
  ]);
  assert.equal(defaultItems[0].kind, 'manifest');
  assert.equal(defaultItems[2].kind, 'script');

  // Custom mode can interleave templates and scripts.
  const customItems = collectTemplateScriptItems(templates, scripts, 'custom', [
    'script:demo',
    'manifest:template-plugin:sync',
    'script:second-script',
  ]);
  assert.deepEqual(customItems.map((item) => item.key), [
    'script:demo',
    'manifest:template-plugin:sync',
    'script:second-script',
    'manifest:template-plugin:checkin',
  ]);
  assert.equal(customItems[1].kind, 'manifest');
  assert.equal(customItems[3].kind, 'manifest');
});

test('collectTemplateScriptItems appends unlisted rows in template-first order and respects full order for filtered subsets', () => {
  const templates = collectManifestTaskTemplates([templatePlugin], 'en-US');
  const scripts = [
    { ...demoScript, id: 'second-script', name: 'Second Script' },
    { ...demoScript, id: 'demo', name: 'Demo Script' },
  ];

  const partialItems = collectTemplateScriptItems(templates, scripts, 'custom', [
    'manifest:template-plugin:sync',
    'script:demo',
  ]);
  assert.deepEqual(partialItems.map((item) => item.key), [
    'manifest:template-plugin:sync',
    'script:demo',
    'manifest:template-plugin:checkin',
    'script:second-script',
  ]);

  const filteredTemplates = filterManifestTaskTemplates(templates, 'sync');
  const filteredScripts = filterTaskScripts(scripts, 'demo');
  assert.deepEqual(
    filteredTemplates.map((template) => template.key),
    ['template-plugin:sync'],
  );
  assert.deepEqual(
    filteredScripts.map((script) => script.id),
    ['demo'],
  );

  const filteredItems = collectTemplateScriptItems(
    filteredTemplates,
    filteredScripts,
    'custom',
    ['script:demo', 'manifest:template-plugin:sync', 'script:second-script'],
  );
  assert.deepEqual(filteredItems.map((item) => item.key), [
    'script:demo',
    'manifest:template-plugin:sync',
  ]);
});

const proxyProfileFixture = (patch: Partial<ProxyProfile> = {}): ProxyProfile => ({
  id: 'corp',
  name: 'Corp Proxy',
  protocol: 'http',
  host: '127.0.0.1',
  port: 7890,
  enabled: true,
  createdAt: '2026-01-01T00:00:00Z',
  updatedAt: '2026-01-01T00:00:00Z',
  ...patch,
});

test('normalizeTaskProxySelection folds missing/invalid modes to inherit and trims profile ids', () => {
  assert.deepEqual(normalizeTaskProxySelection(undefined), { mode: 'inherit', proxyId: null });
  assert.deepEqual(normalizeTaskProxySelection(null), { mode: 'inherit', proxyId: null });
  assert.deepEqual(
    normalizeTaskProxySelection({ mode: 'inherit', proxyId: 'stale' }),
    { mode: 'inherit', proxyId: null },
  );
  assert.deepEqual(
    normalizeTaskProxySelection({ mode: 'system', proxyId: 'stale' }),
    { mode: 'system', proxyId: null },
  );
  assert.deepEqual(
    normalizeTaskProxySelection({ mode: 'direct', proxyId: 'stale' }),
    { mode: 'direct', proxyId: null },
  );
  assert.deepEqual(
    normalizeTaskProxySelection({ mode: 'profile', proxyId: '  corp  ' }),
    { mode: 'profile', proxyId: 'corp' },
  );
  assert.deepEqual(
    normalizeTaskProxySelection({ mode: 'profile', proxyId: '   ' }),
    { mode: 'profile', proxyId: null },
  );
  assert.deepEqual(
    normalizeTaskProxySelection({ mode: 'bogus' as ProxySelection['mode'], proxyId: 'x' }),
    { mode: 'inherit', proxyId: null },
  );
});

test('isTaskProxySelectionEqual compares normalized selections', () => {
  assert.equal(isTaskProxySelectionEqual(undefined, { mode: 'inherit' }), true);
  assert.equal(
    isTaskProxySelectionEqual({ mode: 'inherit', proxyId: 'x' }, { mode: 'inherit', proxyId: null }),
    true,
  );
  assert.equal(
    isTaskProxySelectionEqual({ mode: 'profile', proxyId: ' corp ' }, { mode: 'profile', proxyId: 'corp' }),
    true,
  );
  assert.equal(
    isTaskProxySelectionEqual({ mode: 'profile', proxyId: 'corp' }, { mode: 'profile', proxyId: 'other' }),
    false,
  );
  assert.equal(
    isTaskProxySelectionEqual({ mode: 'profile', proxyId: null }, { mode: 'profile', proxyId: undefined }),
    true,
  );
  assert.equal(
    isTaskProxySelectionEqual({ mode: 'system' }, { mode: 'direct' }),
    false,
  );
});

test('isTaskProxySelectionValid requires an enabled matching profile only in profile mode', () => {
  const profiles = [
    proxyProfileFixture(),
    proxyProfileFixture({ id: 'disabled', name: 'Disabled', enabled: false }),
  ];
  assert.equal(isTaskProxySelectionValid({ mode: 'inherit' }, profiles), true);
  assert.equal(isTaskProxySelectionValid({ mode: 'system' }, []), true);
  assert.equal(isTaskProxySelectionValid({ mode: 'direct' }, []), true);
  assert.equal(isTaskProxySelectionValid({ mode: 'profile', proxyId: 'corp' }, profiles), true);
  assert.equal(isTaskProxySelectionValid({ mode: 'profile', proxyId: ' corp ' }, profiles), true);
  assert.equal(isTaskProxySelectionValid({ mode: 'profile', proxyId: 'disabled' }, profiles), false);
  assert.equal(isTaskProxySelectionValid({ mode: 'profile', proxyId: 'missing' }, profiles), false);
  assert.equal(isTaskProxySelectionValid({ mode: 'profile', proxyId: null }, profiles), false);
  assert.equal(isTaskProxySelectionValid({ mode: 'profile', proxyId: '' }, profiles), false);
});

test('buildTaskProxySelectionPayload drops stale profile ids for non-profile modes', () => {
  assert.deepEqual(
    buildTaskProxySelectionPayload({ mode: 'inherit', proxyId: 'corp' }),
    { mode: 'inherit', proxyId: null },
  );
  assert.deepEqual(
    buildTaskProxySelectionPayload({ mode: 'system', proxyId: 'corp' }),
    { mode: 'system', proxyId: null },
  );
  assert.deepEqual(
    buildTaskProxySelectionPayload({ mode: 'direct', proxyId: 'corp' }),
    { mode: 'direct', proxyId: null },
  );
  assert.deepEqual(
    buildTaskProxySelectionPayload({ mode: 'profile', proxyId: ' corp ' }),
    { mode: 'profile', proxyId: 'corp' },
  );
  assert.deepEqual(
    buildTaskProxySelectionPayload({ mode: 'profile', proxyId: '  ' }),
    { mode: 'profile', proxyId: null },
  );
});

test('formatTaskProxyBadge hides inherit and flags disabled or missing profiles', () => {
  const profiles = [
    proxyProfileFixture(),
    proxyProfileFixture({ id: 'unnamed', name: '   ' }),
    proxyProfileFixture({ id: 'disabled', name: 'Old Proxy', enabled: false }),
  ];
  const labels = {
    direct: 'Direct',
    system: 'System',
    profile: (name: string) => `Proxy: ${name}`,
    missingProfile: 'Proxy unavailable',
  };
  assert.equal(formatTaskProxyBadge(undefined, profiles, labels), null);
  assert.equal(formatTaskProxyBadge(null, profiles, labels), null);
  assert.equal(formatTaskProxyBadge({ mode: 'inherit' }, profiles, labels), null);
  assert.deepEqual(
    formatTaskProxyBadge({ mode: 'direct' }, profiles, labels),
    { label: 'Direct', warning: false },
  );
  assert.deepEqual(
    formatTaskProxyBadge({ mode: 'system' }, profiles, labels),
    { label: 'System', warning: false },
  );
  assert.deepEqual(
    formatTaskProxyBadge({ mode: 'profile', proxyId: 'corp' }, profiles, labels),
    { label: 'Proxy: Corp Proxy', warning: false },
  );
  assert.deepEqual(
    formatTaskProxyBadge({ mode: 'profile', proxyId: 'unnamed' }, profiles, labels),
    { label: 'Proxy: unnamed', warning: false },
  );
  assert.deepEqual(
    formatTaskProxyBadge({ mode: 'profile', proxyId: 'disabled' }, profiles, labels),
    { label: 'Proxy: Old Proxy', warning: true },
  );
  assert.deepEqual(
    formatTaskProxyBadge({ mode: 'profile', proxyId: 'missing' }, profiles, labels),
    { label: 'Proxy unavailable', warning: true },
  );
  assert.deepEqual(
    formatTaskProxyBadge({ mode: 'profile', proxyId: null }, profiles, labels),
    { label: 'Proxy unavailable', warning: true },
  );
});

test('formatTaskProxyBadge treats unavailable profile pools as non-warning fallbacks', () => {
  const labels = {
    direct: 'Direct',
    system: 'System',
    profile: (name: string) => `Proxy: ${name}`,
    missingProfile: 'Proxy unavailable',
  };
  const loaded = [
    proxyProfileFixture(),
    proxyProfileFixture({ id: 'disabled', name: 'Old Proxy', enabled: false }),
  ];
  // Load failure: unresolved profile shows its id without a warning.
  assert.deepEqual(
    formatTaskProxyBadge(
      { mode: 'profile', proxyId: 'corp' },
      [],
      labels,
      { profilesUnavailable: true },
    ),
    { label: 'Proxy: corp', warning: false },
  );
  // Loading: profile badges stay hidden until the pool settles to avoid flicker.
  assert.equal(
    formatTaskProxyBadge(
      { mode: 'profile', proxyId: 'corp' },
      [],
      labels,
      { profilesUnavailable: true, profilesLoading: true },
    ),
    null,
  );
  // Profile mode without an id has nothing to fall back to.
  assert.equal(
    formatTaskProxyBadge(
      { mode: 'profile', proxyId: null },
      [],
      labels,
      { profilesUnavailable: true },
    ),
    null,
  );
  // Once a matching profile exists the normal match/disabled logic applies.
  assert.deepEqual(
    formatTaskProxyBadge(
      { mode: 'profile', proxyId: 'corp' },
      loaded,
      labels,
      { profilesUnavailable: true },
    ),
    { label: 'Proxy: Corp Proxy', warning: false },
  );
  assert.deepEqual(
    formatTaskProxyBadge(
      { mode: 'profile', proxyId: 'disabled' },
      loaded,
      labels,
      { profilesUnavailable: true },
    ),
    { label: 'Proxy: Old Proxy', warning: true },
  );
  // Without profilesUnavailable a missing profile remains a warning.
  assert.deepEqual(
    formatTaskProxyBadge({ mode: 'profile', proxyId: 'corp' }, [], labels, {}),
    { label: 'Proxy unavailable', warning: true },
  );
  // Direct/system badges ignore pool availability.
  assert.deepEqual(
    formatTaskProxyBadge(
      { mode: 'direct' },
      [],
      labels,
      { profilesUnavailable: true, profilesLoading: true },
    ),
    { label: 'Direct', warning: false },
  );
});

test('isTaskSecretField recognises secret flags and password inputs', () => {
  assert.equal(isTaskSecretField({ type: 'text' }), false);
  assert.equal(isTaskSecretField({ type: 'text', secret: true }), true);
  assert.equal(isTaskSecretField({ type: 'password' }), true);
  assert.equal(isTaskSecretField({ type: 'textarea', secret: true }), true);
  assert.equal(isTaskSecretField({ type: 'textarea' }), false);
});

test('resolveTaskSecretFieldState covers saved, edited, cleared and empty states', () => {
  assert.equal(
    resolveTaskSecretFieldState({ saved: true, cleared: false, draft: '', touched: false }),
    'saved',
  );
  assert.equal(
    resolveTaskSecretFieldState({ saved: true, cleared: false, draft: 'typed' }),
    'edited',
  );
  assert.equal(
    resolveTaskSecretFieldState({ saved: true, cleared: false, draft: '', touched: true }),
    'edited',
  );
  assert.equal(
    resolveTaskSecretFieldState({ saved: false, cleared: false, draft: 'new' }),
    'edited',
  );
  assert.equal(
    resolveTaskSecretFieldState({ saved: true, cleared: true, draft: '', touched: true }),
    'cleared',
  );
  assert.equal(
    resolveTaskSecretFieldState({ saved: false, cleared: true, draft: '' }),
    'cleared',
  );
  assert.equal(
    resolveTaskSecretFieldState({ saved: false, cleared: false, draft: '', touched: false }),
    'empty',
  );
});

test('isSavedUnmodifiedTaskSecret is true only for untouched saved secrets', () => {
  assert.equal(
    isSavedUnmodifiedTaskSecret({ saved: true, cleared: false, draft: '', touched: false }),
    true,
  );
  assert.equal(
    isSavedUnmodifiedTaskSecret({ saved: true, cleared: false, draft: '' }),
    true,
  );
  assert.equal(
    isSavedUnmodifiedTaskSecret({ saved: true, cleared: true, draft: '' }),
    false,
  );
  assert.equal(
    isSavedUnmodifiedTaskSecret({ saved: true, cleared: false, draft: '', touched: true }),
    false,
  );
  assert.equal(
    isSavedUnmodifiedTaskSecret({ saved: true, cleared: false, draft: 'x' }),
    false,
  );
  assert.equal(
    isSavedUnmodifiedTaskSecret({ saved: false, cleared: false, draft: '' }),
    false,
  );
});

test('resolveMaskedSecretInput strips mask bullets from input made on the mask', () => {
  assert.equal(MASKED_SECRET_DISPLAY, '••••••••••••');
  // Typing replaces the selected mask with the real secret.
  assert.equal(resolveMaskedSecretInput('s3cret-value'), 's3cret-value');
  // Appending or prepending without selecting the mask keeps only new text.
  assert.equal(resolveMaskedSecretInput(`${MASKED_SECRET_DISPLAY}abc`), 'abc');
  assert.equal(resolveMaskedSecretInput(`abc${MASKED_SECRET_DISPLAY}`), 'abc');
  assert.equal(resolveMaskedSecretInput('•••••abc•••••••'), 'abc');
  // Backspacing part or all of the mask yields an empty draft.
  assert.equal(resolveMaskedSecretInput('•••••••••••'), '');
  assert.equal(resolveMaskedSecretInput(''), '');
  // Pasted multiline secrets keep their line breaks.
  assert.equal(resolveMaskedSecretInput('a=1\nb=2'), 'a=1\nb=2');
});

test('isMaskedSecretDisplay and isSubmitableTaskSecretValue never accept the mask', () => {
  assert.equal(isMaskedSecretDisplay(MASKED_SECRET_DISPLAY), true);
  assert.equal(isMaskedSecretDisplay('•••••'), true);
  assert.equal(isMaskedSecretDisplay('  ••••••  '), true);
  assert.equal(isMaskedSecretDisplay(''), false);
  assert.equal(isMaskedSecretDisplay('s3cret'), false);

  assert.equal(isSubmitableTaskSecretValue(MASKED_SECRET_DISPLAY), false);
  assert.equal(isSubmitableTaskSecretValue('•••••'), false);
  assert.equal(isSubmitableTaskSecretValue(''), false);
  assert.equal(isSubmitableTaskSecretValue('   '), false);
  assert.equal(isSubmitableTaskSecretValue('s3cret'), true);
  assert.equal(isSubmitableTaskSecretValue('  s3cret  '), true);
  assert.equal(isSubmitableTaskSecretValue('a=1\nb=2'), true);
});

const browserCaptureScript = (
  overrides: Partial<PluginTaskScript> = {},
  capture: Partial<PluginTaskBrowserCaptureConfig> = {},
): PluginTaskScript => ({
  ...demoScript,
  fields: [field({ key: 'baseUrl', defaultValue: 'https://default.example.com' })],
  browserCapture: {
    urlField: 'baseUrl',
    entryPath: '/console',
    localStorageKeys: [],
    onCaptureAction: 'sync_browser_session',
    ...capture,
  },
  ...overrides,
});

const browserCaptureTask = (
  overrides: Partial<PluginTaskView> = {},
): PluginTaskView => makeTask({
  id: 'browser-task',
  source: 'script',
  scriptId: 'demo',
  values: { baseUrl: 'https://example.com' },
  ...overrides,
});

test('resolveTaskBrowserEntryUrl joins baseUrl and entryPath with trailing slashes normalized', () => {
  const script = browserCaptureScript();
  assert.equal(
    resolveTaskBrowserEntryUrl(browserCaptureTask(), [script], []),
    'https://example.com/console',
  );
  assert.equal(
    resolveTaskBrowserEntryUrl(
      browserCaptureTask({ values: { baseUrl: 'https://example.com///' } }),
      [script],
      [],
    ),
    'https://example.com/console',
  );
  assert.equal(
    resolveTaskBrowserEntryUrl(
      browserCaptureTask({ values: { baseUrl: '  https://example.com/  ' } }),
      [script],
      [],
    ),
    'https://example.com/console',
  );
  const scriptWithoutEntryPath = browserCaptureScript();
  delete (scriptWithoutEntryPath.browserCapture as Partial<PluginTaskBrowserCaptureConfig>)
    .entryPath;
  assert.equal(
    resolveTaskBrowserEntryUrl(
      browserCaptureTask({ values: { baseUrl: 'https://example.com' } }),
      [scriptWithoutEntryPath],
      [],
    ),
    'https://example.com/console',
    'missing entryPath falls back to the backend default /console',
  );
});

test('resolveTaskBrowserEntryUrl normalises base urls like normalise_browser_url', () => {
  const script = browserCaptureScript();
  assert.equal(
    resolveTaskBrowserEntryUrl(
      browserCaptureTask({ values: { baseUrl: 'example.com' } }),
      [script],
      [],
    ),
    'https://example.com/console',
  );
  for (const badUrl of [
    'https://exa\nmple.com',
    'https://example.com/\u0001',
    `https://example.com/${'a'.repeat(2048)}`,
  ]) {
    assert.equal(
      resolveTaskBrowserEntryUrl(
        browserCaptureTask({ values: { baseUrl: badUrl } }),
        [script],
        [],
      ),
      null,
      `expected ${JSON.stringify(badUrl)} to be rejected`,
    );
  }
});

test('resolveTaskBrowserEntryUrl prefers draftValues over task values and field defaults', () => {
  const script = browserCaptureScript();
  assert.equal(
    resolveTaskBrowserEntryUrl(
      browserCaptureTask(),
      [script],
      [],
      { baseUrl: 'https://draft.example.com' },
    ),
    'https://draft.example.com/console',
  );
  assert.equal(
    resolveTaskBrowserEntryUrl(
      browserCaptureTask(),
      [script],
      [],
      { baseUrl: '   ' },
    ),
    'https://example.com/console',
  );
  assert.equal(
    resolveTaskBrowserEntryUrl(
      browserCaptureTask({ values: {} }),
      [script],
      [],
    ),
    'https://default.example.com/console',
  );
});

test('resolveTaskBrowserEntryUrl resolves manifest tasks and custom url fields', () => {
  const capture = {
    urlField: 'siteUrl',
    entryPath: '/checkin',
    localStorageKeys: [],
    onCaptureAction: 'sync_browser_session',
  };
  const plugin = makePluginWithTasks('plugin-browser', {
    tasks: [makeManifestTask({
      id: 'checkin',
      fields: [field({ key: 'siteUrl' })],
      browserCapture: capture,
    })],
  });
  const task = makeTask({
    id: 'manifest-browser',
    source: 'manifest',
    scriptId: null,
    pluginId: 'plugin-browser',
    pluginTaskId: 'checkin',
    values: { siteUrl: 'https://manifest.example.com' },
  });
  assert.equal(
    resolveTaskBrowserEntryUrl(task, [], [plugin]),
    'https://manifest.example.com/checkin',
  );
});

test('resolveTaskBrowserEntryUrl returns null when browserCapture or the url is missing', () => {
  assert.equal(resolveTaskBrowserEntryUrl(browserCaptureTask(), [demoScript], []), null);
  const script = browserCaptureScript();
  assert.equal(
    resolveTaskBrowserEntryUrl(browserCaptureTask({ values: {} }), [script], [], null),
    'https://default.example.com/console',
  );
  assert.equal(
    resolveTaskBrowserEntryUrl(
      browserCaptureTask({ values: {} }),
      [browserCaptureScript({ fields: [field({ key: 'baseUrl' })] })],
      [],
    ),
    null,
  );
  assert.equal(
    resolveTaskBrowserEntryUrl(
      browserCaptureTask({ values: { baseUrl: '   ' } }),
      [browserCaptureScript({ fields: [] })],
      [],
    ),
    null,
  );
});

test('resolveTaskBrowserEntryUrl rejects non-http(s) protocols', () => {
  for (const badUrl of [
    'javascript:alert(1)',
    'file:///etc/passwd',
    'data:text/html,<script>alert(1)</script>',
    'ftp://example.com',
    'not a url',
  ]) {
    assert.equal(
      resolveTaskBrowserEntryUrl(
        browserCaptureTask({ values: { baseUrl: badUrl } }),
        [browserCaptureScript()],
        [],
      ),
      null,
      `expected ${badUrl} to be rejected`,
    );
  }
});

test('resolveTaskBrowserEntryUrl rejects invalid entry paths', () => {
  for (const badPath of [
    '',
    '   ',
    ' /console',
    'console',
    '/a/../b',
    '/bad\npath',
    '/bad\u0000path',
    `/${'a'.repeat(256)}`,
  ]) {
    assert.equal(
      resolveTaskBrowserEntryUrl(
        browserCaptureTask(),
        [browserCaptureScript({}, { entryPath: badPath })],
        [],
      ),
      null,
      `expected ${JSON.stringify(badPath)} to be rejected`,
    );
  }
  assert.equal(
    resolveTaskBrowserEntryUrl(
      browserCaptureTask(),
      [browserCaptureScript({}, { entryPath: `/${'a'.repeat(255)}` })],
      [],
    ),
    `https://example.com/${'a'.repeat(255)}`,
    '256 characters is within the backend entry path limit',
  );
});

test('task table column defs decouple default minimum widths from shrink limits', () => {
  const instanceDefs = new Map(
    TASK_INSTANCES_COLUMN_DEFS.map((column) => [column.key, column]),
  );
  assert.equal(instanceDefs.get('task')?.defaultMinWidth, 240);
  assert.equal(instanceDefs.get('task')?.minWidth, 120);
  assert.equal(instanceDefs.get('schedule')?.defaultMinWidth, 210);
  assert.equal(instanceDefs.get('schedule')?.minWidth, 100);
  assert.equal(instanceDefs.get('lastRun')?.defaultMinWidth, 170);
  assert.equal(instanceDefs.get('lastRun')?.minWidth, 96);
  assert.equal(instanceDefs.get('enabled')?.defaultMinWidth, 58);
  assert.equal(instanceDefs.get('enabled')?.minWidth, 42);
  assert.equal(instanceDefs.get('actions')?.defaultMinWidth, 148);
  assert.equal(instanceDefs.get('actions')?.minWidth, 88);

  const scriptDefs = new Map(
    TASK_SCRIPTS_COLUMN_DEFS.map((column) => [column.key, column]),
  );
  assert.equal(scriptDefs.get('script')?.defaultMinWidth, 250);
  assert.equal(scriptDefs.get('script')?.minWidth, 120);
  assert.equal(scriptDefs.get('defaultSchedule')?.defaultMinWidth, 160);
  assert.equal(scriptDefs.get('defaultSchedule')?.minWidth, 88);
  assert.equal(scriptDefs.get('instances')?.defaultMinWidth, 82);
  assert.equal(scriptDefs.get('instances')?.minWidth, 52);
  assert.equal(scriptDefs.get('enabled')?.defaultMinWidth, 58);
  assert.equal(scriptDefs.get('enabled')?.minWidth, 42);
  assert.equal(scriptDefs.get('notify')?.defaultMinWidth, 58);
  assert.equal(scriptDefs.get('notify')?.minWidth, 42);
  assert.equal(scriptDefs.get('actions')?.defaultMinWidth, 172);
  assert.equal(scriptDefs.get('actions')?.minWidth, 88);
});

test('task table column width specs use the shrink lower bounds', () => {
  assert.deepEqual(TASK_INSTANCES_COLUMN_SPECS.task, { minWidth: 120 });
  assert.deepEqual(TASK_INSTANCES_COLUMN_SPECS.schedule, { minWidth: 100 });
  assert.deepEqual(TASK_INSTANCES_COLUMN_SPECS.lastRun, { minWidth: 96 });
  assert.deepEqual(TASK_INSTANCES_COLUMN_SPECS.enabled, { minWidth: 42 });
  assert.deepEqual(TASK_INSTANCES_COLUMN_SPECS.actions, { minWidth: 88 });

  assert.deepEqual(TASK_SCRIPTS_COLUMN_SPECS.script, { minWidth: 120 });
  assert.deepEqual(TASK_SCRIPTS_COLUMN_SPECS.defaultSchedule, { minWidth: 88 });
  assert.deepEqual(TASK_SCRIPTS_COLUMN_SPECS.instances, { minWidth: 52 });
  assert.deepEqual(TASK_SCRIPTS_COLUMN_SPECS.enabled, { minWidth: 42 });
  assert.deepEqual(TASK_SCRIPTS_COLUMN_SPECS.notify, { minWidth: 42 });
  assert.deepEqual(TASK_SCRIPTS_COLUMN_SPECS.actions, { minWidth: 88 });
});

test('buildTaskInstancesTableGridLayout keeps the default baseline before customization', () => {
  assert.deepEqual(buildTaskInstancesTableGridLayout(false), {
    gridTemplateColumns:
      'minmax(240px, 2fr) minmax(210px, 1.7fr) minmax(170px, 1.35fr) 58px minmax(148px, auto)',
    minWidth: 894,
  });
  assert.deepEqual(buildTaskInstancesTableGridLayout(true), {
    gridTemplateColumns:
      '28px minmax(240px, 2fr) minmax(210px, 1.7fr) minmax(170px, 1.35fr) 58px minmax(148px, auto)',
    minWidth: 932,
  });
});

test('buildTaskInstancesTableGridLayout shrinks every column to its lower bound', () => {
  assert.deepEqual(
    buildTaskInstancesTableGridLayout(false, {
      task: 120,
      schedule: 100,
      lastRun: 96,
      enabled: 42,
      actions: 88,
    }),
    {
      gridTemplateColumns: '120px 100px 96px 42px 88px',
      minWidth: 514,
    },
  );
  assert.deepEqual(
    buildTaskInstancesTableGridLayout(true, { enabled: 42, actions: 88 }),
    {
      gridTemplateColumns:
        '28px minmax(240px, 2fr) minmax(210px, 1.7fr) minmax(170px, 1.35fr) 42px 88px',
      minWidth: 856,
    },
  );
});

test('buildTaskInstancesTableGridLayout clamps custom widths to the shrink bounds', () => {
  assert.deepEqual(
    buildTaskInstancesTableGridLayout(false, { task: 10, schedule: 10, enabled: 10 }),
    {
      gridTemplateColumns:
        '120px 100px minmax(170px, 1.35fr) 42px minmax(148px, auto)',
      minWidth: 648,
    },
  );
  assert.deepEqual(
    buildTaskInstancesTableGridLayout(false, { actions: 88 }),
    {
      gridTemplateColumns:
        'minmax(240px, 2fr) minmax(210px, 1.7fr) minmax(170px, 1.35fr) 58px 88px',
      minWidth: 834,
    },
  );
  assert.deepEqual(
    buildTaskInstancesTableGridLayout(true, { task: 9999 }),
    {
      gridTemplateColumns:
        '28px 1200px minmax(210px, 1.7fr) minmax(170px, 1.35fr) 58px minmax(148px, auto)',
      minWidth: 1892,
    },
  );
});

test('buildTaskScriptsTableGridLayout keeps the default baseline before customization', () => {
  assert.deepEqual(buildTaskScriptsTableGridLayout(false), {
    gridTemplateColumns:
      'minmax(250px, 2.2fr) minmax(160px, 1.3fr) 82px 58px 58px minmax(172px, auto)',
    minWidth: 858,
  });
  assert.deepEqual(buildTaskScriptsTableGridLayout(true), {
    gridTemplateColumns:
      '28px minmax(250px, 2.2fr) minmax(160px, 1.3fr) 82px 58px 58px minmax(172px, auto)',
    minWidth: 896,
  });
});

test('buildTaskScriptsTableGridLayout shrinks every column to its lower bound', () => {
  assert.deepEqual(
    buildTaskScriptsTableGridLayout(false, {
      script: 120,
      defaultSchedule: 88,
      instances: 52,
      enabled: 42,
      notify: 42,
      actions: 88,
    }),
    {
      gridTemplateColumns: '120px 88px 52px 42px 42px 88px',
      minWidth: 510,
    },
  );
  assert.deepEqual(
    buildTaskScriptsTableGridLayout(true, { actions: 88 }),
    {
      gridTemplateColumns:
        '28px minmax(250px, 2.2fr) minmax(160px, 1.3fr) 82px 58px 58px 88px',
      minWidth: 812,
    },
  );
});

test('buildTaskScriptsTableGridLayout clamps custom widths to the shrink bounds', () => {
  assert.deepEqual(
    buildTaskScriptsTableGridLayout(false, { script: 10, instances: 10, actions: 10 }),
    {
      gridTemplateColumns:
        '120px minmax(160px, 1.3fr) 52px 58px 58px 88px',
      minWidth: 614,
    },
  );
  assert.deepEqual(
    buildTaskScriptsTableGridLayout(false, { actions: 88 }),
    {
      gridTemplateColumns:
        'minmax(250px, 2.2fr) minmax(160px, 1.3fr) 82px 58px 58px 88px',
      minWidth: 774,
    },
  );
  assert.deepEqual(
    buildTaskScriptsTableGridLayout(false, { script: 9999 }),
    {
      gridTemplateColumns:
        '1200px minmax(160px, 1.3fr) 82px 58px 58px minmax(172px, auto)',
      minWidth: 1808,
    },
  );
});
