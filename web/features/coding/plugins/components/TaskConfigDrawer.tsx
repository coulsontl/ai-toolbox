import React from 'react';
import {
  App,
  AppButton,
  Drawer,
  Input,
  InputNumber,
  Select,
  TimePicker,
} from '@/ui';
import dayjs from 'dayjs';
import { Globe, Save, X } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import { AppSwitch } from '@/components/common/AppSwitch';
import {
  getPluginTask,
  openPluginTaskBrowser,
  patchPluginTask,
  previewPluginTaskCron,
  revealPluginTaskSecret,
  runPluginTaskAction,
  savePluginTask,
  type InstalledPluginRecord,
  type PluginTaskCronPreview,
  type PluginTaskManifest,
  type PluginTaskRunResult,
  type PluginTaskSchedule,
  type PluginTaskScript,
  type PluginTaskView,
  type ProxySelection,
} from '@/services';
import { useProxyProfiles } from '@/features/settings/hooks/useProxyProfiles';
import { isWebRuntime } from '@/platform/runtimeCapabilities';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  TASK_CRON_PRESETS,
  buildTaskProxySelectionPayload,
  defaultValuesForFields,
  formatTaskTimestamp,
  isSubmitableTaskSecretValue,
  isTaskProxySelectionEqual,
  isTaskProxySelectionValid,
  normalizeTaskProxySelection,
  resolveManifestTaskTitle,
  resolveTaskFieldsAndActions,
  taskRunnerLabel,
  taskSourceLabel,
  taskTimezoneOptions,
  validateDeclarativeFields,
  type ResolvedTaskDefinition,
  type TaskCronPresetId,
} from '../utils/taskHelpers';
import ChannelProxySelect from './ChannelProxySelect';
import TaskBrowserSessionModal, {
  type TaskBrowserChangedPayload,
} from './TaskBrowserSessionModal';
import TaskDeclarativeForm, { type TaskActionFeedback } from './TaskDeclarativeForm';
import styles from './TaskOverlays.module.less';

export type TaskConfigTarget =
  | { kind: 'new'; script: PluginTaskScript }
  | { kind: 'edit'; task: PluginTaskView }
  | { kind: 'new-manifest'; plugin: InstalledPluginRecord; manifestTask: PluginTaskManifest };

interface TaskConfigDrawerProps {
  open: boolean;
  target: TaskConfigTarget | null;
  scripts: PluginTaskScript[];
  installedPlugins: InstalledPluginRecord[];
  onClose: () => void;
  onSaved: (task: PluginTaskView) => void;
}

type ScheduleMode = 'daily' | 'interval' | 'cron';

const DAILY_CRON_PATTERN = /^(\d{1,2})[ \t]+(\d{1,2})[ \t]+\*[ \t]+\*[ \t]+\*$/;
const DEFAULT_CRON = '0 9 * * *';

const padTime = (value: number) => String(value).padStart(2, '0');

const dailyTimeToCron = (time: string): string => {
  const [hourText = '9', minuteText = '0'] = time.split(':');
  const hour = Number(hourText);
  const minute = Number(minuteText);
  if (!Number.isFinite(hour) || !Number.isFinite(minute)) return DEFAULT_CRON;
  return `${minute} ${hour} * * *`;
};

const cronToDailyTime = (expression: string): string | null => {
  const match = expression.trim().match(DAILY_CRON_PATTERN);
  if (!match) return null;
  const minute = Number(match[1]);
  const hour = Number(match[2]);
  if (minute > 59 || hour > 23) return null;
  return `${padTime(hour)}:${padTime(minute)}`;
};

const TaskConfigDrawer: React.FC<TaskConfigDrawerProps> = ({
  open,
  target,
  scripts,
  installedPlugins,
  onClose,
  onSaved,
}) => {
  const { t, i18n } = useTranslation();
  const { message } = App.useApp();
  // Keep the last real target while the drawer plays its close transition:
  // the parent clears `target` immediately, which would otherwise unmount the
  // form content and flash the empty-state hint before the drawer disappears.
  const retainedTargetRef = React.useRef<TaskConfigTarget | null>(target);
  if (target) retainedTargetRef.current = target;
  const activeTarget = target ?? retainedTargetRef.current;
  const targetKey = activeTarget
    ? activeTarget.kind === 'new'
      ? `new:${activeTarget.script.id}`
      : activeTarget.kind === 'new-manifest'
        ? `new-manifest:${activeTarget.plugin.id}:${activeTarget.manifestTask.id}`
        : `edit:${activeTarget.task.id}`
    : '';
  const initializedKeyRef = React.useRef<string | null>(null);
  const previewSeqRef = React.useRef(0);
  const revealSeqRef = React.useRef(0);
  const {
    profiles: proxyProfiles,
    loading: proxyProfilesLoading,
    loadFailed: proxyProfilesLoadFailed,
  } = useProxyProfiles(open);

  const [name, setName] = React.useState('');
  const [description, setDescription] = React.useState('');
  const [timeoutSecs, setTimeoutSecs] = React.useState(60);
  const [notifyAllowed, setNotifyAllowed] = React.useState(true);
  const [notifyOnFailure, setNotifyOnFailure] = React.useState(true);
  const [maxRetries, setMaxRetries] = React.useState(0);
  const [retryDelayMinutes, setRetryDelayMinutes] = React.useState(10);
  const [proxySelection, setProxySelection] = React.useState<ProxySelection>({ mode: 'inherit' });
  const [values, setValues] = React.useState<Record<string, unknown>>({});
  const [secretValues, setSecretValues] = React.useState<Record<string, string>>({});
  const [clearSecrets, setClearSecrets] = React.useState<string[]>([]);
  const [revealedSecrets, setRevealedSecrets] = React.useState<Record<string, string>>({});
  const [revealingSecretKeys, setRevealingSecretKeys] = React.useState<Record<string, boolean>>({});
  const [editedSecretKeys, setEditedSecretKeys] = React.useState<string[]>([]);
  const [statusSummary, setStatusSummary] = React.useState<Record<string, string>>({});
  const [scheduleMode, setScheduleMode] = React.useState<ScheduleMode>('cron');
  const [dailyTime, setDailyTime] = React.useState('09:00');
  const [intervalMinutes, setIntervalMinutes] = React.useState(30);
  const [cronExpr, setCronExpr] = React.useState(DEFAULT_CRON);
  const [timezone, setTimezone] = React.useState('');
  const [jitterMinutes, setJitterMinutes] = React.useState(0);
  const [preview, setPreview] = React.useState<PluginTaskCronPreview | null>(null);
  const [previewLoading, setPreviewLoading] = React.useState(false);
  const [feedback, setFeedback] = React.useState<TaskActionFeedback | null>(null);
  const [actionBusyId, setActionBusyId] = React.useState<string | null>(null);
  const [browserModalOpen, setBrowserModalOpen] = React.useState(false);
  const [browserOpening, setBrowserOpening] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);
  const [saving, setSaving] = React.useState(false);

  const editingTask = activeTarget?.kind === 'edit' ? activeTarget.task : null;
  const newScript = activeTarget?.kind === 'new' ? activeTarget.script : null;
  const newManifest = activeTarget?.kind === 'new-manifest' ? activeTarget : null;
  const currentRunner = editingTask?.runner
    ?? newManifest?.manifestTask.runner
    ?? 'sandbox';

  const resolution = React.useMemo<ResolvedTaskDefinition & { manifestTask?: PluginTaskManifest }>(() => {
    if (activeTarget?.kind === 'edit') {
      return resolveTaskFieldsAndActions(activeTarget.task, scripts, installedPlugins);
    }
    if (activeTarget?.kind === 'new') {
      return {
        fields: activeTarget.script.fields ?? [],
        actions: activeTarget.script.actions ?? [],
        statusFields: activeTarget.script.statusFields ?? [],
        browserCapture: activeTarget.script.browserCapture ?? null,
        script: activeTarget.script,
        plugin: null,
      };
    }
    if (activeTarget?.kind === 'new-manifest') {
      const { manifestTask, plugin } = activeTarget;
      return {
        fields: manifestTask.fields ?? [],
        actions: manifestTask.actions ?? [],
        statusFields: manifestTask.statusFields ?? [],
        browserCapture: manifestTask.browserCapture ?? null,
        script: null,
        plugin,
        manifestTask,
      };
    }
    return {
      fields: [],
      actions: [],
      statusFields: [],
      browserCapture: null,
      script: null,
      plugin: null,
    };
  }, [activeTarget, installedPlugins, scripts]);

  const desktopRuntime = !isWebRuntime();
  const browserCapture = resolution.browserCapture;
  const hasAuthTypeField = resolution.fields.some((field) => field.key === 'authType');
  const showBrowserLogin = desktopRuntime
    && Boolean(editingTask)
    && Boolean(browserCapture)
    && (!hasAuthTypeField || String(values.authType ?? '') === 'cookie');

  React.useEffect(() => {
    if (!open) {
      initializedKeyRef.current = null;
      revealSeqRef.current += 1;
      setRevealedSecrets({});
      setRevealingSecretKeys({});
      setEditedSecretKeys([]);
      setBrowserModalOpen(false);
      setBrowserOpening(false);
      return;
    }
    if (!target || initializedKeyRef.current === targetKey) return;
    initializedKeyRef.current = targetKey;
    revealSeqRef.current += 1;
    setRevealedSecrets({});
    setRevealingSecretKeys({});
    setEditedSecretKeys([]);
    setBrowserModalOpen(false);
    setBrowserOpening(false);

    const task = target.kind === 'edit' ? target.task : null;
    const script = target.kind === 'new' ? target.script : null;
    const manifestTarget = target.kind === 'new-manifest' ? target : null;
    const manifestTask = manifestTarget?.manifestTask ?? null;
    const initialResolution = task
      ? resolveTaskFieldsAndActions(task, scripts, installedPlugins)
      : manifestTarget
        ? {
          fields: manifestTarget.manifestTask.fields ?? [],
          actions: manifestTarget.manifestTask.actions ?? [],
          statusFields: manifestTarget.manifestTask.statusFields ?? [],
          browserCapture: manifestTarget.manifestTask.browserCapture ?? null,
          script: null,
          plugin: manifestTarget.plugin,
        }
        : {
          fields: script?.fields ?? [],
          actions: script?.actions ?? [],
          statusFields: script?.statusFields ?? [],
          browserCapture: script?.browserCapture ?? null,
          script,
          plugin: null,
        };
    const schedule: PluginTaskSchedule = task?.schedule
      ?? script?.defaultSchedule
      ?? manifestTask?.defaultSchedule
      ?? { kind: 'cron', expr: DEFAULT_CRON };
    const initialNotifyAllowed = manifestTarget
      ? Boolean(manifestTarget.plugin.permissions?.includes('tasks:notify'))
      : task?.notifyAllowed ?? script?.notifyAllowed ?? true;

    setName(
      task?.name
      ?? script?.name
      ?? (manifestTask ? resolveManifestTaskTitle(manifestTask, i18n.language) : ''),
    );
    setDescription(task?.description ?? script?.description ?? manifestTask?.description ?? '');
    setTimeoutSecs(
      task?.timeoutSecs ?? script?.defaultTimeoutSecs ?? (manifestTask?.timeoutSecs || 60),
    );
    setNotifyAllowed(initialNotifyAllowed);
    setNotifyOnFailure(task?.notifyOnFailure ?? true);
    setMaxRetries(Math.min(5, Math.max(0, Math.round(task?.maxRetries ?? 0))));
    setRetryDelayMinutes(Math.min(180, Math.max(1, Math.round(task?.retryDelayMinutes ?? 10))));
    setJitterMinutes(Math.min(60, Math.max(0, Math.round(task?.jitterMinutes ?? 0))));
    setValues({
      ...defaultValuesForFields(initialResolution.fields),
      ...(task?.values ?? {}),
    });
    setSecretValues({});
    setClearSecrets([]);
    setProxySelection(normalizeTaskProxySelection(task?.proxySelection));
    setStatusSummary(task?.statusSummary ?? {});
    setFeedback(null);
    setActionBusyId(null);
    setFormError(null);
    setSaving(false);
    setTimezone(schedule.kind === 'cron' ? (schedule.timezone ?? '').trim() : '');

    if (schedule.kind === 'interval') {
      setScheduleMode('interval');
      setIntervalMinutes(schedule.minutes);
      setCronExpr(DEFAULT_CRON);
      setDailyTime('09:00');
    } else {
      setCronExpr(schedule.expr || DEFAULT_CRON);
      const fixedTime = cronToDailyTime(schedule.expr);
      if (fixedTime) {
        setScheduleMode('daily');
        setDailyTime(fixedTime);
      } else {
        setScheduleMode('cron');
        setDailyTime('09:00');
      }
    }
  }, [i18n.language, installedPlugins, open, scripts, target, targetKey]);

  const effectiveCron = scheduleMode === 'interval'
    ? ''
    : scheduleMode === 'daily'
      ? dailyTimeToCron(dailyTime)
      : cronExpr.trim();

  React.useEffect(() => {
    if (!open || scheduleMode === 'interval' || !effectiveCron) {
      setPreview(null);
      setPreviewLoading(false);
      return undefined;
    }
    const sequence = previewSeqRef.current + 1;
    previewSeqRef.current = sequence;
    setPreviewLoading(true);
    const previewTimezone = timezone.trim() || null;
    const timer = window.setTimeout(() => {
      void previewPluginTaskCron(effectiveCron, 3, previewTimezone)
        .then((result) => {
          if (previewSeqRef.current !== sequence) return;
          setPreview(result);
          setPreviewLoading(false);
        })
        .catch((error) => {
          if (previewSeqRef.current !== sequence) return;
          setPreview({
            valid: false,
            nextRuns: [],
            error: formatPluginError(error),
          });
          setPreviewLoading(false);
        });
    }, 350);
    return () => window.clearTimeout(timer);
  }, [effectiveCron, open, scheduleMode, timezone]);

  const sourceLabel = React.useMemo(() => {
    if (editingTask) {
      const sourceText = [
        taskSourceLabel(editingTask.source, t),
        taskRunnerLabel(editingTask.runner, t),
      ].join(' · ');
      const targetName = resolution.script?.name
        || resolution.plugin?.displayName
        || resolution.plugin?.packageName
        || editingTask.entry
        || editingTask.pluginTaskId
        || editingTask.scriptId
        || t('plugins.tasks.config.unknownSource');
      return `${sourceText} · ${targetName}`;
    }
    if (newScript) {
      return [
        taskSourceLabel('script', t),
        taskRunnerLabel('sandbox', t),
        newScript.name,
      ].join(' · ');
    }
    if (newManifest) {
      return [
        taskSourceLabel('manifest', t),
        taskRunnerLabel(newManifest.manifestTask.runner, t),
        newManifest.plugin.displayName || newManifest.plugin.packageName,
      ].join(' · ');
    }
    return '';
  }, [editingTask, newManifest, newScript, resolution, t]);

  const handleRevealSecret = async (key: string): Promise<string | null> => {
    if (!editingTask) return null;
    const cached = revealedSecrets[key];
    if (cached !== undefined) return cached;
    if (revealingSecretKeys[key]) return null;
    const sequence = revealSeqRef.current;
    setRevealingSecretKeys((current) => ({ ...current, [key]: true }));
    try {
      const value = await revealPluginTaskSecret(editingTask.id, key);
      if (sequence !== revealSeqRef.current) return null;
      if (typeof value !== 'string') {
        message.error(t('plugins.tasks.config.revealSecretMissing'));
        return null;
      }
      setRevealedSecrets((current) => ({ ...current, [key]: value }));
      return value;
    } catch (error) {
      if (sequence !== revealSeqRef.current) return null;
      message.error(
        t('plugins.tasks.config.revealSecretFailed', { error: formatPluginError(error) }),
      );
      return null;
    } finally {
      if (sequence === revealSeqRef.current) {
        setRevealingSecretKeys((current) => {
          const next = { ...current };
          delete next[key];
          return next;
        });
      }
    }
  };

  const handleSecretChange = (key: string, value: string) => {
    const savedSecret = Boolean(editingTask?.savedSecrets?.[key]);
    if (savedSecret && value === '') {
      // Emptying a saved secret (visible or masked) means "clear it on save":
      // the form shows the cleared hint/undo action, required validation sees
      // no value and the backend receives the key in clearSecrets. Typing again
      // removes the key from clearSecrets and resumes normal editing.
      setClearSecrets((current) => (
        current.includes(key) ? current : [...current, key]
      ));
      setSecretValues((current) => {
        const next = { ...current };
        delete next[key];
        return next;
      });
      setEditedSecretKeys((current) => current.filter((item) => item !== key));
      return;
    }
    if (value.trim() && clearSecrets.includes(key)) {
      setClearSecrets((current) => current.filter((item) => item !== key));
    }
    const revealedValue = revealedSecrets[key];
    const matchesRevealed = !clearSecrets.includes(key)
      && revealedValue !== undefined
      && value === revealedValue;
    if (matchesRevealed) {
      // Reverting to the exact revealed plaintext is not an edit; drop the
      // draft so hiding again returns to the fixed-length mask.
      setSecretValues((current) => {
        const next = { ...current };
        delete next[key];
        return next;
      });
      setEditedSecretKeys((current) => current.filter((item) => item !== key));
      return;
    }
    setSecretValues((current) => ({ ...current, [key]: value }));
    setEditedSecretKeys((current) => (
      current.includes(key) ? current : [...current, key]
    ));
  };

  const handleClearSecretChange = (key: string, clear: boolean) => {
    setClearSecrets((current) => (
      clear ? [...new Set([...current, key])] : current.filter((item) => item !== key)
    ));
    if (clear) {
      setSecretValues((current) => {
        const next = { ...current };
        delete next[key];
        return next;
      });
      setEditedSecretKeys((current) => current.filter((item) => item !== key));
    }
  };

  const handleValueChange = (key: string, value: unknown) => {
    setValues((current) => ({ ...current, [key]: value }));
  };

  const handlePresetChange = (presetId: TaskCronPresetId) => {
    const preset = TASK_CRON_PRESETS.find((candidate) => candidate.id === presetId);
    if (!preset) return;
    const fixedTime = cronToDailyTime(preset.expr);
    if (fixedTime) {
      setScheduleMode('daily');
      setDailyTime(fixedTime);
    } else {
      setScheduleMode('cron');
      setCronExpr(preset.expr);
    }
    setCronExpr(preset.expr);
  };

  const cronPresetLabel = (presetId: TaskCronPresetId): string => {
    switch (presetId) {
      case 'dailyNine':
        return t('plugins.tasks.presets.dailyNine');
      case 'dailyFiveAfterMidnight':
        return t('plugins.tasks.presets.dailyFiveAfterMidnight');
      case 'hourly':
        return t('plugins.tasks.presets.hourly');
      case 'everyThirtyMinutes':
        return t('plugins.tasks.presets.everyThirtyMinutes');
      default:
        return t('plugins.tasks.presets.mondayNine');
    }
  };

  const handleAction = async (actionId: string) => {
    if (!editingTask) {
      message.info(t('plugins.tasks.config.saveBeforeAction'));
      return;
    }
    if (!isTaskProxySelectionEqual(proxySelection, editingTask.proxySelection)) {
      message.info(t('plugins.tasks.config.saveProxyBeforeAction'));
      return;
    }
    const hasUnsavedSecrets = clearSecrets.length > 0
      || editedSecretKeys.some((key) => (secretValues[key] ?? '').trim() !== '');
    if (hasUnsavedSecrets) {
      message.info(t('plugins.tasks.config.saveSecretsBeforeAction'));
      return;
    }
    setActionBusyId(actionId);
    setFeedback(null);
    try {
      const result = await runPluginTaskAction(editingTask.id, actionId, values);
      const patchedValues = result.outcome.patchForm ?? null;
      if (patchedValues) {
        setValues((current) => ({ ...current, ...patchedValues }));
      }
      setStatusSummary((current) => ({
        ...current,
        ...(result.outcome.statusPatch ?? {}),
        ...(result.task.statusSummary ?? {}),
      }));
      setFeedback({ outcome: result.outcome });
    } catch (error) {
      setFeedback({
        outcome: { success: false, status: 'failed' },
        error: formatPluginError(error),
      });
    } finally {
      setActionBusyId(null);
    }
  };

  const clearBrowserCookieDraft = () => {
    setSecretValues((current) => {
      if (!('cookie' in current)) return current;
      const next = { ...current };
      delete next.cookie;
      return next;
    });
    setClearSecrets((current) => current.filter((key) => key !== 'cookie'));
    setEditedSecretKeys((current) => current.filter((key) => key !== 'cookie'));
    setRevealedSecrets((current) => {
      if (!('cookie' in current)) return current;
      const next = { ...current };
      delete next.cookie;
      return next;
    });
  };

  const applyBrowserSyncedTask = (
    task: PluginTaskView,
    patchForm: Record<string, unknown> | null,
    outcome?: TaskActionFeedback['outcome'] | null,
  ) => {
    const previousValues = editingTask?.values ?? {};
    const changedValues: Record<string, unknown> = {};
    for (const [key, value] of Object.entries(task.values ?? {})) {
      if (JSON.stringify(value) !== JSON.stringify(previousValues[key])) {
        changedValues[key] = value;
      }
    }
    setValues((current) => ({
      ...current,
      ...changedValues,
      ...(patchForm ?? {}),
    }));
    setStatusSummary((current) => ({
      ...current,
      ...(outcome?.statusPatch ?? {}),
      ...(task.statusSummary ?? {}),
    }));
    if (outcome) setFeedback({ outcome });
    clearBrowserCookieDraft();
    onSaved(task);
  };

  const handleBrowserCaptured = (result: PluginTaskRunResult) => {
    applyBrowserSyncedTask(
      result.task,
      result.outcome.patchForm ?? null,
      result.outcome,
    );
  };

  const handleBrowserExternalSync = async (payload: TaskBrowserChangedPayload) => {
    if (!editingTask || !payload.captured || !payload.success) return;
    try {
      const latest = await getPluginTask(editingTask.id);
      if (!latest) return;
      applyBrowserSyncedTask(latest, null, {
        success: true,
        status: 'success',
        message: payload.message ?? null,
      });
    } catch {
      // The global task view listener already reports the sync failure toast.
    }
  };

  const handleOpenBrowserLogin = async () => {
    if (!editingTask || !browserCapture || browserOpening) return;
    setBrowserOpening(true);
    setFormError(null);
    try {
      const rawBaseUrl = values[browserCapture.urlField];
      const draftBaseUrl = typeof rawBaseUrl === 'string'
        ? rawBaseUrl.trim() || null
        : null;
      const status = await openPluginTaskBrowser(
        editingTask.id,
        draftBaseUrl,
        null,
        values,
        'cookie_only',
      );
      if (!status.supported) {
        message.error(t('plugins.tasks.browser.unsupported'));
        return;
      }
      setBrowserModalOpen(true);
    } catch (error) {
      message.error(
        t('plugins.tasks.toast.browserOpenFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setBrowserOpening(false);
    }
  };

  const handleSave = async () => {
    if (!target) return;
    const trimmedName = name.trim();
    if (!trimmedName) {
      setFormError(t('plugins.tasks.config.nameRequired'));
      return;
    }
    if (scheduleMode === 'cron' && !effectiveCron) {
      setFormError(t('plugins.tasks.config.cronRequired'));
      return;
    }
    const unchangedOnLoadFailure = proxyProfilesLoadFailed
      && Boolean(editingTask)
      && isTaskProxySelectionEqual(proxySelection, editingTask?.proxySelection);
    if (
      currentRunner !== 'event'
      && proxySelection.mode === 'profile'
      && !proxyProfilesLoading
      && !unchangedOnLoadFailure
      && !isTaskProxySelectionValid(proxySelection, proxyProfiles)
    ) {
      setFormError(t('plugins.tasks.config.proxyProfileRequired'));
      return;
    }
    // Event-runner tasks never show the proxy selector and keep no usable
    // frontend proxy field, so they must not overwrite it on save.
    const proxySelectionPayload = currentRunner === 'event'
      ? {}
      : { proxySelection: buildTaskProxySelectionPayload(proxySelection) };
    const secrets = Object.fromEntries(
      editedSecretKeys
        .map((key) => [key, secretValues[key] ?? ''] as const)
        .filter(([, value]) => isSubmitableTaskSecretValue(value)),
    );
    const clearedKeys = clearSecrets.filter((key) => !secrets[key]);
    const effectiveSecrets: Record<string, boolean> = {
      ...(editingTask?.savedSecrets ?? {}),
    };
    for (const key of Object.keys(secrets)) {
      effectiveSecrets[key] = true;
    }
    for (const key of clearedKeys) {
      delete effectiveSecrets[key];
    }
    const missing = validateDeclarativeFields(resolution.fields, values, effectiveSecrets);
    if (missing.length > 0) {
      const labels = missing.map((key) => (
        resolution.fields.find((field) => field.key === key)?.label ?? key
      ));
      setFormError(t('plugins.tasks.config.requiredMissing', { fields: labels.join(', ') }));
      return;
    }

    const trimmedTimezone = timezone.trim();
    const schedule: PluginTaskSchedule = scheduleMode === 'interval'
      ? { kind: 'interval', minutes: intervalMinutes }
      : trimmedTimezone
        ? { kind: 'cron', expr: effectiveCron, timezone: trimmedTimezone }
        : { kind: 'cron', expr: effectiveCron };
    const normalizedMaxRetries = Math.min(5, Math.max(0, Math.round(maxRetries)));
    const normalizedRetryDelay = Math.min(180, Math.max(1, Math.round(retryDelayMinutes)));
    setSaving(true);
    setFormError(null);
    try {
      let saved: PluginTaskView;
      if (target.kind === 'new') {
        saved = await savePluginTask({
          source: 'script',
          runner: 'sandbox',
          scriptId: target.script.id,
          domains: target.script.domains ?? [],
          name: trimmedName,
          description: description.trim(),
          schedule,
          jitterMinutes,
          timeoutSecs,
          ...proxySelectionPayload,
          enabled: true,
          notifyAllowed,
          notifyOnFailure,
          maxRetries: normalizedMaxRetries,
          retryDelayMinutes: normalizedRetryDelay,
          values,
          secrets,
          clearSecrets: clearedKeys,
        });
      } else if (target.kind === 'new-manifest') {
        saved = await savePluginTask({
          source: 'manifest',
          runner: target.manifestTask.runner,
          pluginId: target.plugin.id,
          pluginTaskId: target.manifestTask.id,
          entry: target.manifestTask.entry || null,
          tabId: target.manifestTask.tabId ?? null,
          domains: target.manifestTask.domains?.length
            ? target.manifestTask.domains
            : (target.plugin.netAllowHosts ?? []),
          name: trimmedName,
          description: description.trim(),
          schedule,
          jitterMinutes,
          timeoutSecs,
          ...proxySelectionPayload,
          enabled: true,
          notifyAllowed,
          notifyOnFailure,
          maxRetries: normalizedMaxRetries,
          retryDelayMinutes: normalizedRetryDelay,
          values,
          secrets,
          clearSecrets: clearedKeys,
        });
      } else {
        saved = await patchPluginTask(target.task.id, {
          name: trimmedName,
          description: description.trim(),
          schedule,
          jitterMinutes,
          timeoutSecs,
          ...proxySelectionPayload,
          notifyAllowed,
          notifyOnFailure,
          maxRetries: normalizedMaxRetries,
          retryDelayMinutes: normalizedRetryDelay,
          values,
          secrets,
          clearSecrets: clearedKeys,
        });
      }
      message.success(t('plugins.tasks.config.saveSuccess'));
      onSaved(saved);
      onClose();
    } catch (error) {
      setFormError(
        t('plugins.tasks.config.saveFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setSaving(false);
    }
  };

  const handleClose = () => {
    if (!saving) onClose();
  };

  return (
    <>
      <Drawer
        open={open}
      size={720}
      onClose={handleClose}
      rootClassName={styles.drawerRoot}
      closable={!saving}
      mask={{ closable: !saving }}
      title={activeTarget?.kind === 'new' || activeTarget?.kind === 'new-manifest'
        ? t('plugins.tasks.config.createTitle')
        : t('plugins.tasks.config.editTitle')}
      styles={{
        body: {
          display: 'flex',
          flexDirection: 'column',
        },
      }}
      footer={(
        <div className={styles.footerActions}>
          <button type="button" className={styles.actionButton} onClick={handleClose} disabled={saving}>
            <X size={14} aria-hidden="true" />
            <span>{t('plugins.tasks.config.cancel')}</span>
          </button>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            onClick={() => void handleSave()}
            disabled={saving}
          >
            <Save size={14} aria-hidden="true" />
            <span>{saving ? t('plugins.tasks.config.saving') : t('plugins.tasks.config.save')}</span>
          </button>
        </div>
      )}
    >
      <div className={styles.drawerContent}>
        {formError ? <InlineNotice type="error" title={formError} /> : null}

        <section className={styles.sectionCard}>
          <div className={styles.sectionHeader}>
            <h3 className={styles.sectionTitle}>{t('plugins.tasks.config.basicSection')}</h3>
          </div>
          <div className={styles.formRow}>
            <span className={styles.formLabel}>{t('plugins.tasks.config.name')}</span>
            <div className={styles.formControlStack}>
              <Input
                value={name}
                maxLength={100}
                placeholder={t('plugins.tasks.config.namePlaceholder')}
                onChange={(event) => setName(event.target.value)}
              />
            </div>
          </div>
          <div className={styles.formRow}>
            <span className={styles.formLabel}>{t('plugins.tasks.config.description')}</span>
            <div className={styles.formControlStack}>
              <Input.TextArea
                value={description}
                maxLength={2000}
                autoSize={{ minRows: 2, maxRows: 4 }}
                placeholder={t('plugins.tasks.config.descriptionPlaceholder')}
                onChange={(event) => setDescription(event.target.value)}
              />
            </div>
          </div>
          <div className={styles.formRow}>
            <span className={styles.formLabel}>{t('plugins.tasks.config.source')}</span>
            <span className={styles.readonlyValue}>{sourceLabel}</span>
          </div>
          {currentRunner !== 'event' ? (
            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('plugins.tasks.config.proxy')}</span>
              <div className={styles.formControlStack}>
                <ChannelProxySelect
                  context="task"
                  value={proxySelection}
                  onChange={setProxySelection}
                  disabled={saving}
                  profiles={proxyProfiles}
                  profilesLoading={proxyProfilesLoading}
                  profilesLoadFailed={proxyProfilesLoadFailed}
                />
                <span className={styles.formHelper}>{t('plugins.tasks.config.proxyHint')}</span>
              </div>
            </div>
          ) : null}
          <div className={styles.formRow}>
            <span className={styles.formLabel}>{t('plugins.tasks.config.timeout')}</span>
            <div className={styles.formControlStack}>
              <InputNumber
                className={styles.numberInput}
                min={1}
                max={300}
                value={timeoutSecs}
                suffix={t('plugins.tasks.config.secondsUnit')}
                onChange={(next) => setTimeoutSecs(next ?? 60)}
              />
              <span className={styles.formHelper}>{t('plugins.tasks.config.timeoutHint')}</span>
            </div>
          </div>
          <div className={styles.formRow}>
            <span className={styles.formLabel}>{t('plugins.tasks.config.notify')}</span>
            <div className={styles.inlineSwitchRow}>
              <AppSwitch
                checked={notifyAllowed}
                onChange={setNotifyAllowed}
                ariaLabel={t('plugins.tasks.config.notify')}
              />
              <span className={styles.formHelper}>{t('plugins.tasks.config.notifyHint')}</span>
            </div>
          </div>
        </section>

        <section className={styles.sectionCard}>
          <div className={styles.sectionHeader}>
            <h3 className={styles.sectionTitle}>{t('plugins.tasks.config.failureSection')}</h3>
          </div>
          <div className={styles.formRow}>
            <span className={styles.formLabel}>{t('plugins.tasks.config.notifyOnFailure')}</span>
            <div className={styles.formControlStack}>
              <span className={styles.inlineSwitchRow}>
                <AppSwitch
                  checked={notifyOnFailure}
                  disabled={!notifyAllowed}
                  onChange={setNotifyOnFailure}
                  ariaLabel={t('plugins.tasks.config.notifyOnFailure')}
                />
              </span>
              <span className={styles.formHelper}>
                {notifyAllowed
                  ? t('plugins.tasks.config.notifyOnFailureHint')
                  : t('plugins.tasks.config.notifyOnFailureNeedsNotify')}
              </span>
            </div>
          </div>
          <div className={styles.formRow}>
            <span className={styles.formLabel}>{t('plugins.tasks.config.maxRetries')}</span>
            <div className={styles.formControlStack}>
              <InputNumber
                className={styles.numberInput}
                min={0}
                max={5}
                value={maxRetries}
                suffix={t('plugins.tasks.config.retriesUnit')}
                onChange={(next) => setMaxRetries(Math.min(5, Math.max(0, Math.round(next ?? 0))))}
              />
              <span className={styles.formHelper}>{t('plugins.tasks.config.maxRetriesHint')}</span>
            </div>
          </div>
          {maxRetries > 0 ? (
            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('plugins.tasks.config.retryDelayMinutes')}</span>
              <div className={styles.formControlStack}>
                <InputNumber
                  className={styles.numberInput}
                  min={1}
                  max={180}
                  value={retryDelayMinutes}
                  suffix={t('plugins.tasks.config.minutesUnit')}
                  onChange={(next) => setRetryDelayMinutes(
                    Math.min(180, Math.max(1, Math.round(next ?? 10))),
                  )}
                />
                <span className={styles.formHelper}>{t('plugins.tasks.config.retryDelayHint')}</span>
              </div>
            </div>
          ) : null}
        </section>

        <section className={styles.sectionCard}>
          <div className={styles.sectionHeader}>
            <h3 className={styles.sectionTitle}>{t('plugins.tasks.config.scheduleSection')}</h3>
          </div>
          <div className={styles.formRow}>
            <span className={styles.formLabel}>{t('plugins.tasks.config.scheduleMode')}</span>
            <div className={styles.formControlStack}>
              <SegmentedTabs<ScheduleMode>
                value={scheduleMode}
                ariaLabel={t('plugins.tasks.config.scheduleMode')}
                options={[
                  { value: 'daily', label: t('plugins.tasks.config.modeDaily') },
                  { value: 'interval', label: t('plugins.tasks.config.modeInterval') },
                  { value: 'cron', label: t('plugins.tasks.config.modeCron') },
                ]}
                onChange={(next) => setScheduleMode(next)}
              />
            </div>
          </div>
          {scheduleMode === 'daily' ? (
            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('plugins.tasks.config.time')}</span>
              <div className={styles.formControlStack}>
                <TimePicker
                  className={styles.timePicker}
                  value={dayjs(`2000-01-01T${dailyTime}:00`)}
                  format="HH:mm"
                  allowClear={false}
                  onChange={(value) => {
                    if (value) setDailyTime(value.format('HH:mm'));
                  }}
                />
                <span className={styles.formHelper}>{t('plugins.tasks.config.dailyHint')}</span>
              </div>
            </div>
          ) : null}
          {scheduleMode === 'interval' ? (
            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('plugins.tasks.config.interval')}</span>
              <div className={styles.formControlStack}>
                <InputNumber
                  className={styles.numberInput}
                  min={1}
                  max={43200}
                  value={intervalMinutes}
                  suffix={t('plugins.tasks.config.minutesUnit')}
                  onChange={(next) => setIntervalMinutes(next ?? 30)}
                />
                <span className={styles.formHelper}>{t('plugins.tasks.config.intervalHint')}</span>
              </div>
            </div>
          ) : null}
          {scheduleMode === 'cron' ? (
            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('plugins.tasks.config.cronExpression')}</span>
              <div className={styles.formControlStack}>
                <Input
                  className={styles.cronInput}
                  value={cronExpr}
                  placeholder="0 9 * * *"
                  onChange={(event) => setCronExpr(event.target.value)}
                />
                <span className={styles.formHelper}>{t('plugins.tasks.config.cronHint')}</span>
              </div>
            </div>
          ) : null}
          {scheduleMode !== 'interval' ? (
            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('plugins.tasks.config.presets')}</span>
              <div className={styles.formControlStack}>
                <Select
                  className={styles.presetSelect}
                  placeholder={t('plugins.tasks.config.presetsPlaceholder')}
                  options={TASK_CRON_PRESETS.map((preset) => ({
                    value: preset.id,
                    label: cronPresetLabel(preset.id),
                  }))}
                  popupMatchSelectWidth={false}
                  onChange={(value) => handlePresetChange(value as TaskCronPresetId)}
                />
              </div>
            </div>
          ) : null}
          {scheduleMode !== 'interval' ? (
            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('plugins.tasks.config.timezone')}</span>
              <div className={styles.formControlStack}>
                <Select
                  className={styles.timezoneSelect}
                  allowClear
                  value={timezone || undefined}
                  placeholder={t('plugins.tasks.config.timezoneDefault')}
                  options={taskTimezoneOptions(timezone).map((zone) => ({
                    value: zone,
                    label: zone,
                  }))}
                  popupMatchSelectWidth={false}
                  onChange={(value) => setTimezone(typeof value === 'string' ? value : '')}
                />
                <span className={styles.formHelper}>{t('plugins.tasks.config.timezoneHint')}</span>
              </div>
            </div>
          ) : null}
          <div className={styles.formRow}>
            <span className={styles.formLabel}>{t('plugins.tasks.config.jitter')}</span>
            <div className={styles.formControlStack}>
              <InputNumber
                className={styles.numberInput}
                min={0}
                max={60}
                precision={0}
                value={jitterMinutes}
                suffix={t('plugins.tasks.config.minutesUnit')}
                onChange={(next) => setJitterMinutes(Math.min(60, Math.max(0, Math.round(next ?? 0))))}
              />
              <span className={styles.formHelper}>{t('plugins.tasks.config.jitterHint')}</span>
            </div>
          </div>
          {scheduleMode !== 'interval' ? (
            <div className={styles.schedulePreview}>
              {previewLoading ? (
                <span className={styles.previewLoading}>{t('plugins.tasks.config.previewLoading')}</span>
              ) : preview?.valid ? (
                <div className={styles.nextRuns}>
                  <span className={styles.nextRunsLabel}>{t('plugins.tasks.config.nextRuns')}</span>
                  <span className={styles.nextRunsValues}>
                    {preview.nextRuns.map((timestamp) => (
                      formatTaskTimestamp(timestamp, i18n.language, timezone.trim() || null)
                    )).join(' · ')}
                  </span>
                </div>
              ) : preview?.error ? (
                <InlineNotice type="error" title={preview.error} />
              ) : null}
              {jitterMinutes > 0 ? (
                <span className={styles.formHelper}>
                  {t('plugins.tasks.config.jitterPreviewHint', { minutes: jitterMinutes })}
                </span>
              ) : null}
            </div>
          ) : null}
        </section>

        <section className={styles.sectionCard}>
          <div className={styles.sectionHeader}>
            <h3 className={styles.sectionTitle}>{t('plugins.tasks.config.fieldsSection')}</h3>
            <span className={styles.sectionHint}>{t('plugins.tasks.config.fieldsHint')}</span>
          </div>
          <TaskDeclarativeForm
            fields={resolution.fields}
            values={values}
            onValueChange={handleValueChange}
            savedSecrets={editingTask?.savedSecrets ?? {}}
            secretValues={secretValues}
            clearSecrets={clearSecrets}
            onSecretChange={handleSecretChange}
            onClearSecretChange={handleClearSecretChange}
            revealedSecrets={revealedSecrets}
            revealingSecretKeys={revealingSecretKeys}
            onRevealSecret={handleRevealSecret}
            resetKey={`${targetKey}:${open ? 'open' : 'closed'}`}
            actions={resolution.actions}
            onAction={(action) => handleAction(action.id)}
            actionBusyId={actionBusyId}
            statusFields={resolution.statusFields}
            statusSummary={statusSummary}
            feedback={feedback}
          />
          {showBrowserLogin ? (
            <div className={styles.browserLoginBlock}>
              <AppButton
                variant="default"
                size="md"
                loading={browserOpening}
                disabled={saving || browserOpening}
                icon={<Globe size={14} aria-hidden="true" />}
                onClick={() => void handleOpenBrowserLogin()}
              >
                {t('plugins.tasks.config.browserLogin')}
              </AppButton>
              <p className={styles.browserLoginHint}>
                {t('plugins.tasks.config.browserLoginHint')}
              </p>
            </div>
          ) : null}
        </section>
      </div>
      </Drawer>
      <TaskBrowserSessionModal
        open={browserModalOpen}
        taskId={editingTask?.id ?? null}
        taskName={name.trim() || editingTask?.name}
        captureMode="cookie_only"
        draftValues={values}
        onClose={() => setBrowserModalOpen(false)}
        onCaptured={handleBrowserCaptured}
        onExternalSync={handleBrowserExternalSync}
      />
    </>
  );
};

export default TaskConfigDrawer;
