/**
 * Pure helpers behind the scheduled-task workspace.
 *
 * The Rust task engine owns persistence, secrets and scheduling. This module
 * only mirrors the declarative form semantics and produces deterministic
 * labels/summaries so the table, the config drawer and the stage-5 script
 * editor can share one implementation without React or Tauri.
 */

import type { TFunction } from 'i18next';
import type {
  InstalledPluginRecord,
  PluginTaskActionDef,
  PluginTaskBrowserCaptureConfig,
  PluginTaskFieldDef,
  PluginTaskManifest,
  PluginTaskRunner,
  PluginTaskSchedule,
  PluginTaskScript,
  PluginTaskSource,
  PluginTaskStatusFieldDef,
  PluginTaskView,
  ProxyProfile,
  ProxySelection,
} from '@/services';
import {
  normalizePluginListSortMode,
  sortItemsByCustomOrder,
} from './listSortHelpers';
import {
  buildColumnWidthSpecs,
  buildResizableGridLayout,
  type ColumnWidthsMap,
  type ResizableGridColumnDef,
} from '../../../../components/common/TableColumnResize/columnWidths';

/** Ready-made cron expressions shown in the schedule editor. */
export type TaskCronPresetId =
  | 'dailyNine'
  | 'dailyFiveAfterMidnight'
  | 'hourly'
  | 'everyThirtyMinutes'
  | 'mondayNine';

export interface TaskCronPreset {
  id: TaskCronPresetId;
  expr: string;
}

export const TASK_CRON_PRESETS: TaskCronPreset[] = [
  { id: 'dailyNine', expr: '0 9 * * *' },
  { id: 'dailyFiveAfterMidnight', expr: '5 0 * * *' },
  { id: 'hourly', expr: '0 * * * *' },
  { id: 'everyThirtyMinutes', expr: '*/30 * * * *' },
  { id: 'mondayNine', expr: '0 9 * * 1' },
];

/** Common IANA time zones offered by the task schedule editor. */
export const TASK_TIMEZONE_PRESETS: string[] = [
  'Asia/Shanghai',
  'UTC',
  'Asia/Tokyo',
  'Asia/Singapore',
  'Asia/Hong_Kong',
  'America/New_York',
  'America/Los_Angeles',
  'Europe/London',
];

/**
 * Time zone options for a schedule editor.
 *
 * An existing custom IANA zone stays selectable at the top so editing a task
 * never silently drops a value that is not in the preset list.
 */
export const taskTimezoneOptions = (current?: string | null): string[] => {
  const trimmed = (current ?? '').trim();
  if (!trimmed || TASK_TIMEZONE_PRESETS.includes(trimmed)) {
    return [...TASK_TIMEZONE_PRESETS];
  }
  return [trimmed, ...TASK_TIMEZONE_PRESETS];
};

/** Whether a declarative field stores a secret (`secret: true` or `type: 'password'`). */
export const isTaskSecretField = (
  field: Pick<PluginTaskFieldDef, 'secret' | 'type'>,
): boolean => Boolean(field.secret) || field.type === 'password';

/** Whether any field of the script stores a secret value. */
export const taskHasSecretFields = (fields: PluginTaskFieldDef[]): boolean =>
  fields.some((field) => isTaskSecretField(field));

/**
 * Task values without secret/password fields.
 *
 * Used when loading a task instance into the script preview: secrets are never
 * copied into preview form values; the backend decrypts them from the task
 * when `sourceTaskId` is supplied.
 */
export const nonSecretTaskValues = (
  fields: PluginTaskFieldDef[],
  values?: Record<string, unknown> | null,
): Record<string, unknown> => {
  const secretKeys = new Set(
    fields
      .filter((field) => isTaskSecretField(field))
      .map((field) => field.key),
  );
  const result: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(values ?? {})) {
    if (!secretKeys.has(key)) result[key] = value;
  }
  return result;
};

export type TaskSourceFilter = 'all' | PluginTaskSource;
export type TaskStatusFilter = 'all' | 'enabled' | 'running' | 'error';

/**
 * Seed form values from field declarations.
 *
 * Secret defaults are intentionally ignored: the backend strips them, and a
 * password must never be prefilled into a plain form value.
 */
export const defaultValuesForFields = (
  fields: PluginTaskFieldDef[],
): Record<string, unknown> => {
  const values: Record<string, unknown> = {};
  for (const field of fields) {
    if (isTaskSecretField(field)) continue;
    if (field.defaultValue !== undefined && field.defaultValue !== null) {
      values[field.key] = field.defaultValue;
      continue;
    }
    if (field.type === 'switch') {
      values[field.key] = false;
    } else if (field.type === 'multiselect') {
      values[field.key] = [];
    } else if (field.type === 'segmented' && field.options?.length) {
      values[field.key] = field.options[0].value;
    }
  }
  return values;
};

/** Whether a field should render for the current values (`when` linkage). */
export const isFieldVisible = (
  field: PluginTaskFieldDef,
  values: Record<string, unknown>,
): boolean => {
  if (!field.when) return true;
  return String(values[field.when.key] ?? '') === field.when.equals;
};

const hasFieldValue = (
  field: PluginTaskFieldDef,
  values: Record<string, unknown>,
  savedSecrets: Record<string, boolean>,
): boolean => {
  if (isTaskSecretField(field) && savedSecrets[field.key]) return true;
  const value = values[field.key];
  if (field.type === 'switch') return value !== undefined && value !== null;
  if (field.type === 'multiselect') return Array.isArray(value) && value.length > 0;
  if (field.type === 'number') {
    if (typeof value === 'number') return Number.isFinite(value);
    return typeof value === 'string' && value.trim() !== '' && Number.isFinite(Number(value));
  }
  if (value === undefined || value === null) return false;
  return String(value).trim() !== '';
};

/**
 * Keys of visible required fields that have no value.
 *
 * `savedSecrets` must already reflect the current draft: add keys the user just
 * typed and remove keys the user marked for clearing.
 */
export const validateDeclarativeFields = (
  fields: PluginTaskFieldDef[],
  values: Record<string, unknown>,
  savedSecrets: Record<string, boolean>,
): string[] => fields
  .filter((field) => field.required && isFieldVisible(field, values))
  .filter((field) => !hasFieldValue(field, values, savedSecrets))
  .map((field) => field.key);

const padTimePart = (value: number): string => String(value).padStart(2, '0');

const formatCronScheduleSummary = (expr: string, t: TFunction): string => {
  const parts = expr.trim().split(/\s+/);
  if (parts.length === 5) {
    const [minute, hour, dayOfMonth, month, dayOfWeek] = parts;
    const fixedDay = /^\d{1,2}$/.test(minute)
      && /^\d{1,2}$/.test(hour)
      && Number(minute) <= 59
      && Number(hour) <= 23;
    if (fixedDay && dayOfMonth === '*' && month === '*' && dayOfWeek === '*') {
      return t('plugins.tasks.schedule.dailyAt', {
        time: `${padTimePart(Number(hour))}:${padTimePart(Number(minute))}`,
      });
    }
    if (minute === '0' && hour === '*' && dayOfMonth === '*' && month === '*' && dayOfWeek === '*') {
      return t('plugins.tasks.schedule.hourly');
    }
    const everyMinutes = minute.match(/^\*\/(\d{1,3})$/);
    if (everyMinutes && hour === '*' && dayOfMonth === '*' && month === '*' && dayOfWeek === '*') {
      return t('plugins.tasks.schedule.everyMinutes', { minutes: Number(everyMinutes[1]) });
    }
  }
  return t('plugins.tasks.schedule.cronSummary', { expr: expr.trim() });
};

/** Human-readable schedule summary for tables and script cards. */
export const formatTaskScheduleSummary = (
  schedule: PluginTaskSchedule,
  t: TFunction,
  jitterMinutes?: number,
): string => {
  let summary: string;
  if (schedule.kind === 'interval') {
    summary = t('plugins.tasks.schedule.intervalSummary', { minutes: schedule.minutes });
  } else {
    const cronSummary = formatCronScheduleSummary(schedule.expr, t);
    const timezone = schedule.timezone?.trim();
    summary = timezone
      ? t('plugins.tasks.schedule.withTimezone', { summary: cronSummary, timezone })
      : cronSummary;
  }
  if (jitterMinutes && jitterMinutes > 0) {
    return t('plugins.tasks.schedule.withJitter', { summary, minutes: jitterMinutes });
  }
  return summary;
};

/** Compact, locale-neutral duration for dense table cells. */
export const formatTaskDuration = (milliseconds: number | null | undefined): string => {
  if (milliseconds === null || milliseconds === undefined || !Number.isFinite(milliseconds) || milliseconds < 0) {
    return '—';
  }
  if (milliseconds < 1000) return `${Math.round(milliseconds)} ms`;
  if (milliseconds < 60_000) {
    return `${(milliseconds / 1000).toFixed(1).replace(/\.0$/, '')} s`;
  }
  const totalSeconds = Math.round(milliseconds / 1000);
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  if (minutes < 60) return seconds ? `${minutes}m ${seconds}s` : `${minutes}m`;
  const hours = Math.floor(minutes / 60);
  const remainingMinutes = minutes % 60;
  return remainingMinutes ? `${hours}h ${remainingMinutes}m` : `${hours}h`;
};

/** Localized absolute timestamp; empty for missing/invalid input. */
export const formatTaskTimestamp = (
  milliseconds: number | null | undefined,
  language?: string,
  timeZone?: string | null,
): string => {
  if (milliseconds === null || milliseconds === undefined || !Number.isFinite(milliseconds)) {
    return '';
  }
  const date = new Date(milliseconds);
  if (Number.isNaN(date.getTime())) return '';
  const options: Intl.DateTimeFormatOptions = {
    dateStyle: 'medium',
    timeStyle: 'short',
  };
  const zone = timeZone?.trim();
  if (zone) {
    try {
      return new Intl.DateTimeFormat(language || undefined, { ...options, timeZone: zone }).format(date);
    } catch {
      // Fall back to the local timezone when the stored IANA name is invalid.
    }
  }
  try {
    return new Intl.DateTimeFormat(language || undefined, options).format(date);
  } catch {
    return date.toLocaleString();
  }
};

/** Query + source + status filter for the task-instance table. */
export const filterScheduledTasks = (
  tasks: PluginTaskView[],
  query: string,
  sourceFilter: TaskSourceFilter,
  statusFilter: TaskStatusFilter,
): PluginTaskView[] => {
  const needle = query.trim().toLowerCase();
  return tasks.filter((task) => {
    if (sourceFilter !== 'all' && task.source !== sourceFilter) return false;
    if (statusFilter === 'enabled' && !task.enabled) return false;
    if (statusFilter === 'running' && task.lastStatus !== 'running') return false;
    if (statusFilter === 'error' && task.lastStatus !== 'failed') return false;
    if (!needle) return true;
    const haystack = [
      task.name,
      task.description,
      task.id,
      task.scriptId ?? '',
      task.pluginId ?? '',
      task.pluginTaskId ?? '',
      task.entry ?? '',
    ].join('\n').toLowerCase();
    return haystack.includes(needle);
  });
};

/** Query filter for the task-script table. */
export const filterTaskScripts = (
  scripts: PluginTaskScript[],
  query: string,
): PluginTaskScript[] => {
  const needle = query.trim().toLowerCase();
  if (!needle) return scripts;
  return scripts.filter((script) => [
    script.name,
    script.id,
    script.description ?? '',
    script.version ?? '',
    (script.domains ?? []).join(' '),
  ].join('\n').toLowerCase().includes(needle));
};

/** Column keys of the scheduled-task instance table. */
export type TaskInstancesColumnKey =
  | 'dragHandle'
  | 'task'
  | 'schedule'
  | 'lastRun'
  | 'enabled'
  | 'actions';

/** Column keys of the task template & script table. */
export type TaskScriptsColumnKey =
  | 'dragHandle'
  | 'script'
  | 'defaultSchedule'
  | 'instances'
  | 'enabled'
  | 'notify'
  | 'actions';

export const TASK_INSTANCES_COLUMN_DEFS: readonly ResizableGridColumnDef<TaskInstancesColumnKey>[] = [
  { key: 'dragHandle', track: '28px', minWidth: 28, resizable: false },
  { key: 'task', track: 'minmax(240px, 2fr)', minWidth: 120, defaultMinWidth: 240 },
  { key: 'schedule', track: 'minmax(210px, 1.7fr)', minWidth: 100, defaultMinWidth: 210 },
  { key: 'lastRun', track: 'minmax(170px, 1.35fr)', minWidth: 96, defaultMinWidth: 170 },
  { key: 'enabled', track: '58px', minWidth: 42, defaultMinWidth: 58 },
  { key: 'actions', track: 'minmax(148px, auto)', minWidth: 88, defaultMinWidth: 148 },
];

export const TASK_SCRIPTS_COLUMN_DEFS: readonly ResizableGridColumnDef<TaskScriptsColumnKey>[] = [
  { key: 'dragHandle', track: '28px', minWidth: 28, resizable: false },
  { key: 'script', track: 'minmax(250px, 2.2fr)', minWidth: 120, defaultMinWidth: 250 },
  { key: 'defaultSchedule', track: 'minmax(160px, 1.3fr)', minWidth: 88, defaultMinWidth: 160 },
  { key: 'instances', track: '82px', minWidth: 52, defaultMinWidth: 82 },
  { key: 'enabled', track: '58px', minWidth: 42, defaultMinWidth: 58 },
  { key: 'notify', track: '58px', minWidth: 42, defaultMinWidth: 58 },
  { key: 'actions', track: 'minmax(172px, auto)', minWidth: 88, defaultMinWidth: 172 },
];

export const TASK_INSTANCES_COLUMN_SPECS = buildColumnWidthSpecs(TASK_INSTANCES_COLUMN_DEFS);

export const TASK_SCRIPTS_COLUMN_SPECS = buildColumnWidthSpecs(TASK_SCRIPTS_COLUMN_DEFS);

/**
 * Grid template and minimum width of the task-instance table. The drag-handle
 * column only exists while the list is in reorder mode; custom widths override
 * resizable tracks, clamp to each column's shrink lower bound and update the
 * table's minimum scroll width.
 */
export const buildTaskInstancesTableGridLayout = (
  showDragHandle: boolean,
  columnWidths: ColumnWidthsMap<TaskInstancesColumnKey> = {},
): { gridTemplateColumns: string; minWidth: number } => buildResizableGridLayout({
  columns: showDragHandle
    ? TASK_INSTANCES_COLUMN_DEFS
    : TASK_INSTANCES_COLUMN_DEFS.filter((column) => column.key !== 'dragHandle'),
  widths: columnWidths,
  gap: 10,
  horizontalPadding: 28,
});

/** Grid template and minimum width of the task template & script table. */
export const buildTaskScriptsTableGridLayout = (
  showDragHandle: boolean,
  columnWidths: ColumnWidthsMap<TaskScriptsColumnKey> = {},
): { gridTemplateColumns: string; minWidth: number } => buildResizableGridLayout({
  columns: showDragHandle
    ? TASK_SCRIPTS_COLUMN_DEFS
    : TASK_SCRIPTS_COLUMN_DEFS.filter((column) => column.key !== 'dragHandle'),
  widths: columnWidths,
  gap: 10,
  horizontalPadding: 28,
});

/** Sort modes offered by the task list reorder UI. */
export type TaskListSortMode = 'default' | 'custom';

/**
 * Normalize a persisted task list sort mode. Only `custom` is kept; every
 * other value (including `name_asc` / `name_desc`, blanks and unknowns) falls
 * back to `default`.
 */
export const normalizeTaskListSortMode = (raw: unknown): TaskListSortMode => (
  normalizePluginListSortMode(raw) === 'custom' ? 'custom' : 'default'
);

/**
 * Sort task instances for display.
 *
 * `default` keeps the backend order and ignores `order`; `custom` follows the
 * saved task-id order and appends unlisted (new) tasks in their original
 * relative order.
 */
export const sortTaskInstances = <T extends { id: string }>(
  tasks: readonly T[],
  sortMode: TaskListSortMode | string,
  order: readonly string[] | undefined,
): T[] => {
  if (normalizeTaskListSortMode(sortMode) !== 'custom') {
    return [...tasks];
  }
  return sortItemsByCustomOrder(tasks, (task) => task.id, order ?? []);
};

/**
 * Whether a task instance may be deleted from the task table.
 *
 * Every task instance is deletable, including the last manifest instance:
 * deleting it records a manifest-task dismissal in the backend so manifest
 * sync keeps that template at zero instances instead of recreating it.
 */
export const canDeletePluginTask = (
  _task: PluginTaskView,
  _allTasks: PluginTaskView[],
): boolean => true;

export interface ResolvedTaskDefinition {
  fields: PluginTaskFieldDef[];
  actions: PluginTaskActionDef[];
  statusFields: PluginTaskStatusFieldDef[];
  browserCapture: PluginTaskBrowserCaptureConfig | null;
  script: PluginTaskScript | null;
  plugin: InstalledPluginRecord | null;
}

/** One manifest task declaration offered as a template in the new-task menu. */
export interface ManifestTaskTemplate {
  /** Stable `${plugin.id}:${manifestTask.id}` identifier. */
  key: string;
  plugin: InstalledPluginRecord;
  manifestTask: PluginTaskManifest;
  /** Localized title resolved for the active UI language. */
  title: string;
}

/**
 * Localized manifest task title.
 *
 * Uses the same language fallback as `getPluginPageTitle`: exact locale first,
 * then its base language (`zh-CN` → `zh`), then the manifest default title and
 * finally the task id.
 */
export const resolveManifestTaskTitle = (
  manifestTask: PluginTaskManifest,
  language = 'zh',
): string => {
  const titles = manifestTask.titles ?? {};
  return titles[language]
    || titles[language.split('-')[0]]
    || manifestTask.title
    || manifestTask.id;
};

/** Manifest task declarations from enabled plugins, ready for the new-task menu. */
export const collectManifestTaskTemplates = (
  installedPlugins: InstalledPluginRecord[],
  language = 'zh',
): ManifestTaskTemplate[] => {
  const templates: ManifestTaskTemplate[] = [];
  for (const plugin of installedPlugins) {
    if (!plugin.enabled || !Array.isArray(plugin.tasks) || plugin.tasks.length === 0) {
      continue;
    }
    for (const manifestTask of plugin.tasks) {
      templates.push({
        key: `${plugin.id}:${manifestTask.id}`,
        plugin,
        manifestTask,
        title: resolveManifestTaskTitle(manifestTask, language),
      });
    }
  }
  return templates;
};

/** Query filter for manifest task template rows in the templates & scripts table. */
export const filterManifestTaskTemplates = (
  templates: ManifestTaskTemplate[],
  query: string,
): ManifestTaskTemplate[] => {
  const needle = query.trim().toLowerCase();
  if (!needle) return templates;
  return templates.filter((template) => [
    template.title,
    template.manifestTask.id,
    template.manifestTask.description ?? '',
    template.plugin.displayName ?? '',
    template.plugin.packageName ?? '',
    template.plugin.id,
  ].join('\n').toLowerCase().includes(needle));
};

const MANIFEST_TASK_ITEM_PREFIX = 'manifest:';
const SCRIPT_TASK_ITEM_PREFIX = 'script:';

/** Unified sortable key for one manifest task template row. */
export const manifestTaskItemKey = (pluginId: string, manifestTaskId: string): string => (
  `${MANIFEST_TASK_ITEM_PREFIX}${pluginId}:${manifestTaskId}`
);

/** Unified sortable key for one task script row. */
export const scriptTaskItemKey = (scriptId: string): string => (
  `${SCRIPT_TASK_ITEM_PREFIX}${scriptId}`
);

/** One row of the mixed template + script list. */
export type TaskTemplateScriptItem =
  | { kind: 'manifest'; key: string; template: ManifestTaskTemplate }
  | { kind: 'script'; key: string; script: PluginTaskScript };

/**
 * Merge manifest task templates and local scripts into one ordered row list.
 *
 * `default` keeps templates first and scripts after (each in the given order).
 * `custom` follows the unified key order; unlisted (new) rows keep the
 * template-first relative order and are appended at the end.
 */
export const collectTemplateScriptItems = (
  manifestTemplates: readonly ManifestTaskTemplate[],
  scripts: readonly PluginTaskScript[],
  sortMode: TaskListSortMode | string,
  order: readonly string[] | undefined,
): TaskTemplateScriptItem[] => {
  const items: TaskTemplateScriptItem[] = [
    ...manifestTemplates.map((template) => ({
      kind: 'manifest' as const,
      key: manifestTaskItemKey(template.plugin.id, template.manifestTask.id),
      template,
    })),
    ...scripts.map((script) => ({
      kind: 'script' as const,
      key: scriptTaskItemKey(script.id),
      script,
    })),
  ];
  if (normalizeTaskListSortMode(sortMode) !== 'custom') {
    return items;
  }
  return sortItemsByCustomOrder(items, (item) => item.key, order ?? []);
};

/** Number of task instances created from one manifest task declaration. */
export const countManifestTaskInstances = (
  tasks: PluginTaskView[],
  pluginId: string,
  pluginTaskId: string,
): number => tasks.filter((task) => (
  task.source === 'manifest'
  && task.pluginId === pluginId
  && task.pluginTaskId === pluginTaskId
)).length;

/**
 * Cross-page handoff for creating a task directly from the installed-plugin
 * card. `seq` lets the tasks view consume each request exactly once.
 */
export interface PendingNewPluginTask {
  pluginId: string;
  taskId: string;
  seq: number;
}

export interface TaskRowStatusChip {
  key: string;
  label: string;
  value: string;
}

/**
 * Status chips for a task row, excluding blank values and duplicates of the
 * message already rendered in the last-run column.
 */
export const selectTaskRowStatusChips = (
  statusFields: PluginTaskStatusFieldDef[],
  statusSummary: Record<string, string>,
  lastDisplayedMessage?: string | null,
  limit = 3,
): TaskRowStatusChip[] => {
  const normalizedLastMessage = (lastDisplayedMessage ?? '').trim();
  let entries: TaskRowStatusChip[] = statusFields
    .filter((field) => statusSummary[field.key] !== undefined)
    .map((field) => ({
      key: field.key,
      label: field.label,
      value: statusSummary[field.key],
    }));
  if (entries.length === 0) {
    entries = Object.entries(statusSummary).map(([key, value]) => ({
      key,
      label: key,
      value,
    }));
  }
  return entries
    .filter((entry) => {
      if (typeof entry.value !== 'string') return false;
      const trimmedValue = entry.value.trim();
      return trimmedValue !== '' && trimmedValue !== normalizedLastMessage;
    })
    .slice(0, Math.max(0, limit));
};

/**
 * Resolve a task's declarative definition from its source: a local/imported
 * script, a package manifest task, or a page-registered dynamic task (which
 * declares no form fields).
 */
export const resolveTaskFieldsAndActions = (
  task: PluginTaskView,
  scripts: PluginTaskScript[],
  installedPlugins: InstalledPluginRecord[],
): ResolvedTaskDefinition => {
  const script = task.scriptId
    ? scripts.find((candidate) => candidate.id === task.scriptId) ?? null
    : null;
  const plugin = task.pluginId
    ? installedPlugins.find((candidate) => (
      candidate.id === task.pluginId || candidate.spec === task.pluginId
    )) ?? null
    : null;
  const manifestTask = task.pluginTaskId
    ? plugin?.tasks?.find((candidate) => candidate.id === task.pluginTaskId) ?? null
    : null;

  if (task.source === 'script') {
    return {
      fields: script?.fields ?? [],
      actions: script?.actions ?? [],
      statusFields: script?.statusFields ?? [],
      browserCapture: script?.browserCapture ?? null,
      script,
      plugin: null,
    };
  }
  if (task.source === 'manifest') {
    return {
      fields: manifestTask?.fields ?? [],
      actions: manifestTask?.actions ?? [],
      statusFields: manifestTask?.statusFields ?? [],
      browserCapture: manifestTask?.browserCapture ?? null,
      script: null,
      plugin,
    };
  }
  return {
    fields: [],
    actions: [],
    statusFields: [],
    browserCapture: null,
    script: null,
    plugin,
  };
};

/** Whether the resolved task definition declares a built-in browser capture contract. */
export const taskSupportsBrowserCapture = (
  task: PluginTaskView,
  scripts: PluginTaskScript[],
  installedPlugins: InstalledPluginRecord[],
): boolean => resolveTaskFieldsAndActions(task, scripts, installedPlugins).browserCapture !== null;

/** Whether the resolved task definition declares an action with the given id. */
export const taskHasAction = (
  task: PluginTaskView,
  actionId: string,
  scripts: PluginTaskScript[],
  installedPlugins: InstalledPluginRecord[],
): boolean => resolveTaskFieldsAndActions(task, scripts, installedPlugins)
  .actions.some((action) => action.id === actionId);

const MAX_BROWSER_URL_LEN = 2048;
const MAX_BROWSER_ENTRY_PATH_LEN = 256;
/** Unicode control characters (`char::is_control` in Rust = category Cc). */
const CONTROL_CHARACTER_PATTERN = /[\u0000-\u001f\u007f-\u009f]/;

const parseHttpUrl = (raw: string): URL | null => {
  if (CONTROL_CHARACTER_PATTERN.test(raw)) return null;
  try {
    const url = new URL(raw);
    if ((url.protocol !== 'http:' && url.protocol !== 'https:') || !url.hostname) {
      return null;
    }
    return url;
  } catch {
    return null;
  }
};

/**
 * Mirrors `normalise_browser_url` (`tauri/src/coding/url_utils.rs`): trim,
 * reject empty / over-long / control-character input, prepend `https://` when
 * no scheme is given, and accept only `http:` / `https:` URLs with a host.
 */
const normaliseBrowserUrl = (raw: string): URL | null => {
  const trimmed = raw.trim();
  if (
    !trimmed
    || trimmed.length > MAX_BROWSER_URL_LEN
    || CONTROL_CHARACTER_PATTERN.test(trimmed)
  ) {
    return null;
  }
  const hasScheme = /^[A-Za-z0-9+.-]+:\/\//.test(trimmed);
  return parseHttpUrl(hasScheme ? trimmed : `https://${trimmed}`);
};

const firstNonEmptyString = (...candidates: unknown[]): string | null => {
  for (const candidate of candidates) {
    if (typeof candidate !== 'string') continue;
    const trimmed = candidate.trim();
    if (trimmed) return trimmed;
  }
  return null;
};

/**
 * Resolve the `http(s)` entry URL a task's browser capture contract points at.
 *
 * Mirrors `tauri/src/plugins/tasks/browser.rs` (`resolve_base_url` +
 * `resolve_entry_path` + `build_target_url`, and the `https://` auto-prefix
 * from `normalise_browser_url`) so the Web/Docker manual check-in flow opens
 * the same page as the desktop built-in browser. Returns `null` when the
 * contract is missing, the site URL is unset or not HTTP(S), or the entry
 * path is invalid.
 */
export const resolveTaskBrowserEntryUrl = (
  task: PluginTaskView,
  scripts: PluginTaskScript[],
  installedPlugins: InstalledPluginRecord[],
  draftValues?: Record<string, unknown> | null,
): string | null => {
  const resolution = resolveTaskFieldsAndActions(task, scripts, installedPlugins);
  const browserCapture = resolution.browserCapture;
  if (!browserCapture) return null;
  const urlField = browserCapture.urlField?.trim() || 'baseUrl';
  const rawBaseUrl = firstNonEmptyString(
    draftValues?.[urlField],
    task.values?.[urlField],
    resolution.fields.find((field) => field.key === urlField)?.defaultValue,
  );
  if (!rawBaseUrl) return null;
  const baseUrl = normaliseBrowserUrl(rawBaseUrl);
  if (!baseUrl) return null;
  const entryPath = typeof browserCapture.entryPath === 'string'
    ? browserCapture.entryPath
    : '/console';
  if (
    !entryPath.startsWith('/')
    || Array.from(entryPath).length > MAX_BROWSER_ENTRY_PATH_LEN
    || entryPath.includes('..')
    || CONTROL_CHARACTER_PATTERN.test(entryPath)
  ) {
    return null;
  }
  const combined = `${baseUrl.toString().replace(/\/+$/, '')}${entryPath}`;
  const resolved = parseHttpUrl(combined);
  return resolved ? resolved.toString() : null;
};

export const taskSourceLabel = (source: PluginTaskSource, t: TFunction): string => {
  switch (source) {
    case 'script':
      return t('plugins.tasks.source.script');
    case 'manifest':
      return t('plugins.tasks.source.manifest');
    default:
      return t('plugins.tasks.source.dynamic');
  }
};

export const taskRunnerLabel = (runner: PluginTaskRunner, t: TFunction): string => {
  switch (runner) {
    case 'sandbox':
      return t('plugins.tasks.runner.sandbox');
    case 'host':
      return t('plugins.tasks.runner.host');
    default:
      return t('plugins.tasks.runner.event');
  }
};

export const taskStatusLabel = (status: string | null, t: TFunction): string => {
  switch (status) {
    case 'running':
      return t('plugins.tasks.status.running');
    case 'success':
      return t('plugins.tasks.status.success');
    case 'failed':
      return t('plugins.tasks.status.failed');
    case 'cancelled':
      return t('plugins.tasks.status.cancelled');
    case 'skipped':
      return t('plugins.tasks.status.skipped');
    default:
      return t('plugins.tasks.status.never');
  }
};

export const taskTriggerLabel = (trigger: string, t: TFunction): string => {
  switch (trigger) {
    case 'schedule':
      return t('plugins.tasks.trigger.schedule');
    case 'action':
      return t('plugins.tasks.trigger.action');
    case 'manual':
      return t('plugins.tasks.trigger.manual');
    default:
      return trigger;
  }
};

// ---- per-task network proxy selection ---------------------------------------

/**
 * Normalize a task proxy override. Missing, `inherit` and unknown modes all
 * fall back to app-proxy inheritance; non-profile modes never keep a proxy id.
 */
export const normalizeTaskProxySelection = (
  selection?: ProxySelection | null,
): ProxySelection => {
  if (!selection) return { mode: 'inherit', proxyId: null };
  if (selection.mode === 'profile') {
    return { mode: 'profile', proxyId: selection.proxyId?.trim() || null };
  }
  if (selection.mode === 'system' || selection.mode === 'direct') {
    return { mode: selection.mode, proxyId: null };
  }
  return { mode: 'inherit', proxyId: null };
};

/** Whether two task proxy selections are equivalent after normalization. */
export const isTaskProxySelectionEqual = (
  a?: ProxySelection | null,
  b?: ProxySelection | null,
): boolean => {
  const left = normalizeTaskProxySelection(a);
  const right = normalizeTaskProxySelection(b);
  return left.mode === right.mode && (left.proxyId ?? null) === (right.proxyId ?? null);
};

/**
 * `profile` requires an enabled profile from the current pool; every other
 * mode is always valid. Callers skip this check while the pool is loading.
 */
export const isTaskProxySelectionValid = (
  selection: ProxySelection,
  profiles: readonly Pick<ProxyProfile, 'id' | 'enabled'>[],
): boolean => {
  const normalized = normalizeTaskProxySelection(selection);
  if (normalized.mode !== 'profile') return true;
  const proxyId = normalized.proxyId?.trim() ?? '';
  return Boolean(proxyId) && profiles.some(
    (profile) => profile.enabled && profile.id === proxyId,
  );
};

/** Payload shape sent to the backend: no stale `proxyId` for non-profile modes. */
export const buildTaskProxySelectionPayload = (
  selection: ProxySelection,
): ProxySelection => {
  const normalized = normalizeTaskProxySelection(selection);
  if (normalized.mode === 'profile') {
    return { mode: 'profile', proxyId: normalized.proxyId?.trim() || null };
  }
  return { mode: normalized.mode, proxyId: null };
};

export interface TaskProxyBadgeLabels {
  direct: string;
  system: string;
  profile: (name: string) => string;
  missingProfile: string;
}

export interface TaskProxyBadge {
  label: string;
  warning: boolean;
}

export interface TaskProxyBadgeOptions {
  /**
   * The proxy profile pool is still loading or failed to load. A missing
   * profile match is then not a configuration error, so no warning is shown.
   */
  profilesUnavailable?: boolean;
  /**
   * The profile pool request is still in flight: suppress profile badges until
   * it settles so a transient empty list does not flicker.
   */
  profilesLoading?: boolean;
}

/**
 * Compact list badge for a non-default task proxy override. `inherit` returns
 * `null` so default tasks stay free of noise; disabled or missing profiles
 * are still labelled but flagged with `warning: true` once the pool loaded.
 */
export const formatTaskProxyBadge = (
  selection: ProxySelection | null | undefined,
  profiles: readonly Pick<ProxyProfile, 'id' | 'name' | 'enabled'>[],
  labels: TaskProxyBadgeLabels,
  options?: TaskProxyBadgeOptions,
): TaskProxyBadge | null => {
  const normalized = normalizeTaskProxySelection(selection);
  switch (normalized.mode) {
    case 'direct':
      return { label: labels.direct, warning: false };
    case 'system':
      return { label: labels.system, warning: false };
    case 'profile': {
      const proxyId = normalized.proxyId ?? '';
      const found = proxyId
        ? profiles.find((profile) => profile.id === proxyId)
        : undefined;
      if (!found) {
        if (options?.profilesUnavailable) {
          if (options.profilesLoading) return null;
          const fallbackId = proxyId.trim();
          return fallbackId
            ? { label: labels.profile(fallbackId), warning: false }
            : null;
        }
        return { label: labels.missingProfile, warning: true };
      }
      const name = found.name?.trim() || found.id;
      return { label: labels.profile(name), warning: !found.enabled };
    }
    case 'inherit':
    default:
      return null;
  }
};

// ---- saved secret masking ---------------------------------------------------

/** Mask shown for saved secrets until the user reveals or edits them. */
export const MASKED_SECRET_DISPLAY = '••••••••••••';

export type TaskSecretFieldState = 'saved' | 'edited' | 'cleared' | 'empty';

export interface TaskSecretFieldStateInput {
  saved: boolean;
  cleared: boolean;
  /** Current `secretValues[key]` text. */
  draft: string;
  /** Whether `secretValues` has an entry for the key (the user touched it). */
  touched?: boolean;
}

/**
 * Mutually exclusive state of one secret field:
 * - `saved`: stored, not cleared and not edited yet -> show the display mask
 * - `edited`: the user typed or edited a draft value
 * - `cleared`: marked for removal on the next save
 * - `empty`: new secret field with no value yet
 */
export const resolveTaskSecretFieldState = (
  input: TaskSecretFieldStateInput,
): TaskSecretFieldState => {
  if (input.cleared) return 'cleared';
  if (input.touched || input.draft !== '') return 'edited';
  if (input.saved) return 'saved';
  return 'empty';
};

/** Saved, not marked for clearing and not edited yet. */
export const isSavedUnmodifiedTaskSecret = (
  input: TaskSecretFieldStateInput,
): boolean => (
  !input.cleared && !input.touched && input.draft === '' && input.saved
);

/**
 * Turn an input change made on the masked display back into the user's real
 * input: mask bullets never belong to the secret. Backspacing the mask yields
 * an empty draft; typing or pasting after/into it keeps only the new text.
 */
export const resolveMaskedSecretInput = (nextDisplayValue: string): string =>
  nextDisplayValue.replace(/•/g, '');

/** Whether a value is only the display mask and must never be submitted. */
export const isMaskedSecretDisplay = (value: string): boolean => {
  const trimmed = value.trim();
  return trimmed === MASKED_SECRET_DISPLAY || /^•+$/.test(trimmed);
};

/** Non-empty secret text that is not a mask placeholder. */
export const isSubmitableTaskSecretValue = (value: string): boolean => (
  value.trim() !== '' && !isMaskedSecretDisplay(value)
);
