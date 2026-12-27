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
  PluginTaskFieldDef,
  PluginTaskManifest,
  PluginTaskRunner,
  PluginTaskSchedule,
  PluginTaskScript,
  PluginTaskSource,
  PluginTaskStatusFieldDef,
  PluginTaskView,
} from '@/services';
import {
  normalizePluginListSortMode,
  sortItemsByCustomOrder,
} from './listSortHelpers';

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

/** Whether any field of the script stores a secret value. */
export const taskHasSecretFields = (fields: PluginTaskFieldDef[]): boolean =>
  fields.some((field) => Boolean(field.secret) || field.type === 'password');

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
      .filter((field) => Boolean(field.secret) || field.type === 'password')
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
    if (field.secret) continue;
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
  if (field.secret && savedSecrets[field.key]) return true;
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
 * Script and dynamic tasks are always deletable. Manifest tasks are owned by
 * the plugin manifest, but duplicating one creates extra instances under the
 * same `(pluginId, pluginTaskId)`; deleting is allowed only while more than
 * one instance remains so the manifest keeps at least one managed task.
 * Manifest records missing either id are orphans and may always be deleted.
 */
export const canDeletePluginTask = (
  task: PluginTaskView,
  allTasks: PluginTaskView[],
): boolean => {
  if (task.source !== 'manifest') return true;
  const pluginId = (task.pluginId ?? '').trim();
  const pluginTaskId = (task.pluginTaskId ?? '').trim();
  if (!pluginId || !pluginTaskId) return true;
  const siblingCount = allTasks.filter((candidate) => (
    candidate.source === 'manifest'
    && (candidate.pluginId ?? '').trim() === pluginId
    && (candidate.pluginTaskId ?? '').trim() === pluginTaskId
  )).length;
  return siblingCount > 1;
};

export interface ResolvedTaskDefinition {
  fields: PluginTaskFieldDef[];
  actions: PluginTaskActionDef[];
  statusFields: PluginTaskStatusFieldDef[];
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
      script,
      plugin: null,
    };
  }
  if (task.source === 'manifest') {
    return {
      fields: manifestTask?.fields ?? [],
      actions: manifestTask?.actions ?? [],
      statusFields: manifestTask?.statusFields ?? [],
      script: null,
      plugin,
    };
  }
  return { fields: [], actions: [], statusFields: [], script: null, plugin };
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
