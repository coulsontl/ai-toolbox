import React from 'react';
import {
  App,
  Dropdown,
  Select,
  Spin,
  Tooltip,
  type MenuProps,
} from '@/ui';
import { listen } from '@tauri-apps/api/event';
import { save as saveFileDialog } from '@tauri-apps/plugin-dialog';
import { writeTextFile } from '@tauri-apps/plugin-fs';
import {
  Bell,
  Clock,
  Copy,
  Download,
  FileCode2,
  ListChecks,
  Loader2,
  MoreHorizontal,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  Settings2,
  Square,
  Trash2,
  Upload,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { AppSearchInput } from '@/components/common/AppInput';
import { AppSwitch } from '@/components/common/AppSwitch';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import {
  deletePluginTask,
  deleteTaskScript,
  duplicatePluginTask,
  exportTaskScript,
  listPluginTasks,
  listTaskScripts,
  patchPluginTask,
  patchTaskScript,
  runPluginTask,
  stopPluginTask,
  type InstalledPluginRecord,
  type PluginTaskScript,
  type PluginTaskSource,
  type PluginTaskView,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  filterScheduledTasks,
  filterTaskScripts,
  formatTaskDuration,
  formatTaskScheduleSummary,
  formatTaskTimestamp,
  resolveTaskFieldsAndActions,
  taskRunnerLabel,
  taskSourceLabel,
  taskStatusLabel,
  type TaskSourceFilter,
  type TaskStatusFilter,
} from '../utils/taskHelpers';
import TaskConfigDrawer, { type TaskConfigTarget } from './TaskConfigDrawer';
import TaskNotifyModal from './TaskNotifyModal';
import TaskRunsDrawer from './TaskRunsDrawer';
import TaskScriptEditorModal from './TaskScriptEditorModal';
import TaskScriptImportModal from './TaskScriptImportModal';
import styles from './PluginTasksView.module.less';

interface PluginTasksViewProps {
  active: boolean;
  installedPlugins: InstalledPluginRecord[];
  refreshKey: number;
  onCountChange?: (count: number) => void;
}

type Subview = 'instances' | 'scripts';

const PluginTasksView: React.FC<PluginTasksViewProps> = ({
  active,
  installedPlugins,
  refreshKey,
  onCountChange,
}) => {
  const { t, i18n } = useTranslation();
  const { message, modal } = App.useApp();
  const [tasks, setTasks] = React.useState<PluginTaskView[]>([]);
  const [scripts, setScripts] = React.useState<PluginTaskScript[]>([]);
  const [loading, setLoading] = React.useState(true);
  const [refreshing, setRefreshing] = React.useState(false);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [subview, setSubview] = React.useState<Subview>('instances');
  const [query, setQuery] = React.useState('');
  const [sourceFilter, setSourceFilter] = React.useState<TaskSourceFilter>('all');
  const [statusFilter, setStatusFilter] = React.useState<TaskStatusFilter>('all');
  const [configTarget, setConfigTarget] = React.useState<TaskConfigTarget | null>(null);
  const [runsTask, setRunsTask] = React.useState<PluginTaskView | null>(null);
  const [notifyOpen, setNotifyOpen] = React.useState(false);
  const [scriptEditorOpen, setScriptEditorOpen] = React.useState(false);
  const [scriptEditorTarget, setScriptEditorTarget] = React.useState<PluginTaskScript | null>(null);
  const [scriptImportOpen, setScriptImportOpen] = React.useState(false);
  const [busyTaskIds, setBusyTaskIds] = React.useState<Set<string>>(() => new Set());
  const [busyScriptIds, setBusyScriptIds] = React.useState<Set<string>>(() => new Set());
  const loadSequenceRef = React.useRef(0);
  const eventTimerRef = React.useRef<number | null>(null);
  const onCountChangeRef = React.useRef(onCountChange);

  React.useEffect(() => {
    onCountChangeRef.current = onCountChange;
  }, [onCountChange]);

  const setTaskBusy = (id: string, busy: boolean) => {
    setBusyTaskIds((current) => {
      const next = new Set(current);
      if (busy) next.add(id);
      else next.delete(id);
      return next;
    });
  };

  const setScriptBusy = (id: string, busy: boolean) => {
    setBusyScriptIds((current) => {
      const next = new Set(current);
      if (busy) next.add(id);
      else next.delete(id);
      return next;
    });
  };

  const loadAll = React.useCallback(async (silent: boolean): Promise<boolean> => {
    const sequence = loadSequenceRef.current + 1;
    loadSequenceRef.current = sequence;
    if (!silent) setLoading(true);
    const [taskResult, scriptResult] = await Promise.allSettled([
      listPluginTasks(),
      listTaskScripts(),
    ]);
    if (loadSequenceRef.current !== sequence) return false;
    let failure: unknown = null;
    if (taskResult.status === 'fulfilled') {
      setTasks(taskResult.value);
      onCountChangeRef.current?.(taskResult.value.filter((task) => task.enabled).length);
    } else {
      failure = taskResult.reason;
    }
    if (scriptResult.status === 'fulfilled') {
      setScripts(scriptResult.value);
    } else if (failure === null) {
      failure = scriptResult.reason;
    }
    if (!silent) {
      setLoadError(failure === null ? null : formatPluginError(failure));
    }
    setLoading(false);
    return failure === null;
  }, []);

  React.useEffect(() => {
    void loadAll(false);
    return () => {
      if (eventTimerRef.current !== null) {
        window.clearTimeout(eventTimerRef.current);
        eventTimerRef.current = null;
      }
    };
  }, [loadAll]);

  React.useEffect(() => {
    if (refreshKey > 0) {
      void loadAll(true);
    }
  }, [loadAll, refreshKey]);

  React.useEffect(() => {
    let disposed = false;
    let stop: (() => void) | null = null;
    listen('plugin-tasks-changed', () => {
      if (disposed) return;
      if (eventTimerRef.current !== null) {
        window.clearTimeout(eventTimerRef.current);
      }
      eventTimerRef.current = window.setTimeout(() => {
        eventTimerRef.current = null;
        void loadAll(true);
      }, 200);
    }).then((unlisten) => {
      if (disposed) unlisten();
      else stop = unlisten;
    }).catch(() => {
      // The desktop event bridge is optional in browser previews.
    });
    return () => {
      disposed = true;
      if (eventTimerRef.current !== null) {
        window.clearTimeout(eventTimerRef.current);
        eventTimerRef.current = null;
      }
      stop?.();
    };
  }, [loadAll]);

  const hasRunningTask = tasks.some((task) => task.lastStatus === 'running');

  React.useEffect(() => {
    if (!active || !hasRunningTask) return undefined;
    const timer = window.setInterval(() => {
      void loadAll(true);
    }, 2000);
    return () => window.clearInterval(timer);
  }, [active, hasRunningTask, loadAll]);

  const enabledScripts = scripts.filter((script) => script.enabled !== false);
  const filteredTasks = React.useMemo(() => (
    filterScheduledTasks(tasks, query, sourceFilter, statusFilter)
  ), [query, sourceFilter, statusFilter, tasks]);
  const filteredScripts = React.useMemo(() => (
    filterTaskScripts(scripts, query)
  ), [query, scripts]);
  const instanceCountByScript = React.useMemo(() => {
    const counts = new Map<string, number>();
    for (const task of tasks) {
      if (!task.scriptId) continue;
      counts.set(task.scriptId, (counts.get(task.scriptId) ?? 0) + 1);
    }
    return counts;
  }, [tasks]);

  const handleRefresh = async () => {
    setRefreshing(true);
    try {
      const succeeded = await loadAll(true);
      if (succeeded) message.success(t('plugins.tasks.toast.refreshed'));
    } finally {
      setRefreshing(false);
    }
  };

  const handleToggleTask = async (task: PluginTaskView, enabled: boolean) => {
    setTaskBusy(task.id, true);
    try {
      const saved = await patchPluginTask(task.id, { enabled });
      const next = tasks.map((item) => (item.id === saved.id ? saved : item));
      setTasks(next);
      onCountChangeRef.current?.(next.filter((item) => item.enabled).length);
    } catch (error) {
      message.error(t('plugins.tasks.toast.updateTaskFailed', { error: formatPluginError(error) }));
    } finally {
      setTaskBusy(task.id, false);
    }
  };

  const handleRunTask = async (task: PluginTaskView) => {
    setTaskBusy(task.id, true);
    try {
      const result = await runPluginTask(task.id);
      setTasks((current) => current.map((item) => (
        item.id === task.id ? result.task : item
      )));
      if (result.outcome.success) {
        message.success(result.outcome.message || t('plugins.tasks.toast.runSuccess'));
      } else {
        message.error(
          result.outcome.error || result.outcome.message || t('plugins.tasks.toast.runFailed'),
        );
      }
    } catch (error) {
      message.error(t('plugins.tasks.toast.runFailedWithError', { error: formatPluginError(error) }));
    } finally {
      setTaskBusy(task.id, false);
      void loadAll(true);
    }
  };

  const handleStopTask = async (task: PluginTaskView) => {
    setTaskBusy(task.id, true);
    try {
      await stopPluginTask(task.id);
      message.success(t('plugins.tasks.toast.stopped'));
      await loadAll(true);
    } catch (error) {
      message.error(t('plugins.tasks.toast.stopFailed', { error: formatPluginError(error) }));
    } finally {
      setTaskBusy(task.id, false);
    }
  };

  const handleDuplicateTask = async (task: PluginTaskView) => {
    setTaskBusy(task.id, true);
    try {
      await duplicatePluginTask(task.id);
      message.success(t('plugins.tasks.toast.duplicated'));
      await loadAll(true);
    } catch (error) {
      message.error(t('plugins.tasks.toast.duplicateFailed', { error: formatPluginError(error) }));
    } finally {
      setTaskBusy(task.id, false);
    }
  };

  const handleDeleteTask = (task: PluginTaskView) => {
    modal.confirm({
      title: t('plugins.tasks.deleteConfirm.title'),
      content: t('plugins.tasks.deleteConfirm.content', { name: task.name }),
      okText: t('plugins.tasks.actions.deleteTask'),
      cancelText: t('plugins.tasks.config.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          await deletePluginTask(task.id);
          if (configTarget?.kind === 'edit' && configTarget.task.id === task.id) {
            setConfigTarget(null);
          }
          if (runsTask?.id === task.id) setRunsTask(null);
          message.success(t('plugins.tasks.toast.deleted'));
          await loadAll(true);
        } catch (error) {
          message.error(t('plugins.tasks.toast.deleteFailed', { error: formatPluginError(error) }));
        }
      },
    });
  };

  const handleToggleScript = async (
    script: PluginTaskScript,
    patch: { enabled?: boolean; notifyAllowed?: boolean },
  ) => {
    setScriptBusy(script.id, true);
    try {
      const saved = await patchTaskScript(script.id, patch);
      setScripts((current) => current.map((item) => (item.id === saved.id ? saved : item)));
    } catch (error) {
      message.error(t('plugins.tasks.toast.updateScriptFailed', { error: formatPluginError(error) }));
    } finally {
      setScriptBusy(script.id, false);
    }
  };

  const handleImportScript = () => {
    setScriptImportOpen(true);
  };

  const handleScriptImported = async (imported: PluginTaskScript) => {
    setScriptImportOpen(false);
    setSubview('scripts');
    message.success(t('plugins.tasks.toast.importSuccess', { name: imported.name }));
    await loadAll(true);
  };

  const handleExportScript = async (script: PluginTaskScript) => {
    try {
      const exported = await exportTaskScript(script.id);
      const path = await saveFileDialog({
        defaultPath: exported.filename,
        filters: [{
          name: t('plugins.tasks.scripts.exportFilter'),
          extensions: ['js', 'mjs'],
        }],
      });
      if (!path) return;
      await writeTextFile(path, exported.content);
      message.success(t('plugins.tasks.toast.exportSuccess', { filename: exported.filename }));
    } catch (error) {
      message.error(t('plugins.tasks.toast.exportFailed', { error: formatPluginError(error) }));
    }
  };

  const handleDeleteScript = (script: PluginTaskScript) => {
    modal.confirm({
      title: t('plugins.tasks.scripts.deleteConfirmTitle'),
      content: t('plugins.tasks.scripts.deleteConfirmContent', {
        name: script.name,
        count: instanceCountByScript.get(script.id) ?? 0,
      }),
      okText: t('plugins.tasks.scripts.delete'),
      cancelText: t('plugins.tasks.config.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          await deleteTaskScript(script.id);
          if (
            configTarget?.kind === 'new'
            && configTarget.script.id === script.id
          ) {
            setConfigTarget(null);
          }
          if (configTarget?.kind === 'edit' && configTarget.task.scriptId === script.id) {
            setConfigTarget(null);
          }
          if (runsTask?.scriptId === script.id) setRunsTask(null);
          message.success(t('plugins.tasks.toast.scriptDeleted'));
          await loadAll(true);
        } catch (error) {
          message.error(
            t('plugins.tasks.toast.scriptDeleteFailed', { error: formatPluginError(error) }),
          );
        }
      },
    });
  };

  const openNewTask = (script: PluginTaskScript) => {
    setConfigTarget({ kind: 'new', script });
  };

  const handleViewScriptInstances = (script: PluginTaskScript) => {
    setSubview('instances');
    setSourceFilter('script');
    setStatusFilter('all');
    setQuery(script.id);
  };

  const handleEmptyNewTask = () => {
    setSubview('scripts');
    message.info(scripts.length === 0
      ? t('plugins.tasks.empty.importScriptFirst')
      : t('plugins.tasks.empty.enableScriptFirst'));
  };

  const handleWriteScript = () => {
    setScriptEditorTarget(null);
    setScriptEditorOpen(true);
  };

  const handleEditScript = (script: PluginTaskScript) => {
    setScriptEditorTarget(script);
    setScriptEditorOpen(true);
  };

  const handleScriptEditorSaved = async (
    _saved: PluginTaskScript,
    createdTask: PluginTaskView | null,
  ) => {
    setScriptEditorOpen(false);
    setScriptEditorTarget(null);
    setSubview(createdTask ? 'instances' : 'scripts');
    message.success(createdTask
      ? t('plugins.tasks.editor.saveSuccessWithTask')
      : t('plugins.tasks.editor.saveSuccess'));
    await loadAll(true);
  };

  const handleConfigSaved = (saved: PluginTaskView) => {
    const next = tasks.some((task) => task.id === saved.id)
      ? tasks.map((task) => (task.id === saved.id ? saved : task))
      : [saved, ...tasks];
    setTasks(next);
    onCountChangeRef.current?.(next.filter((task) => task.enabled).length);
  };

  const taskSourcePillClass = (source: PluginTaskSource) => {
    switch (source) {
      case 'script':
        return styles.sourcePillScript;
      case 'manifest':
        return styles.sourcePillManifest;
      default:
        return styles.sourcePillDynamic;
    }
  };

  const taskStatusPillClass = (status: string | null) => {
    switch (status) {
      case 'running':
        return styles.statusRunning;
      case 'success':
        return styles.statusSuccess;
      case 'failed':
        return styles.statusFailed;
      case 'cancelled':
        return styles.statusCancelled;
      case 'skipped':
        return styles.statusSkipped;
      default:
        return styles.statusNeutral;
    }
  };

  const taskTargetName = (task: PluginTaskView): string => {
    const resolution = resolveTaskFieldsAndActions(task, scripts, installedPlugins);
    return resolution.script?.name
      || resolution.plugin?.displayName
      || resolution.plugin?.packageName
      || task.entry
      || task.scriptId
      || task.pluginId
      || t('plugins.tasks.config.unknownSource');
  };

  const renderStatusChips = (task: PluginTaskView) => {
    const resolution = resolveTaskFieldsAndActions(task, scripts, installedPlugins);
    let entries = resolution.statusFields
      .filter((field) => task.statusSummary[field.key] !== undefined)
      .map((field) => ({
        key: field.key,
        label: field.label,
        value: task.statusSummary[field.key],
      }));
    if (entries.length === 0) {
      entries = Object.entries(task.statusSummary).map(([key, value]) => ({
        key,
        label: key,
        value,
      }));
    }
    if (entries.length === 0) return null;
    return (
      <div className={styles.statusChipRow}>
        {entries.slice(0, 3).map((entry) => (
          <span className={styles.statusChip} key={entry.key} title={`${entry.label}: ${entry.value}`}>
            <span className={styles.statusChipLabel}>{entry.label}</span>
            <span className={styles.statusChipValue}>{entry.value}</span>
          </span>
        ))}
      </div>
    );
  };

  const taskMenuItems = (task: PluginTaskView): MenuProps['items'] => {
    const manifestManaged = task.source === 'manifest';
    return [
      {
        key: 'duplicate',
        icon: <Copy size={13} aria-hidden="true" />,
        label: t('plugins.tasks.actions.duplicate'),
        onClick: () => void handleDuplicateTask(task),
      },
      { type: 'divider' },
      {
        key: 'delete',
        icon: <Trash2 size={13} aria-hidden="true" />,
        label: manifestManaged
          ? t('plugins.tasks.actions.deleteManifest')
          : t('plugins.tasks.actions.deleteTask'),
        danger: !manifestManaged,
        disabled: manifestManaged,
        onClick: manifestManaged ? undefined : () => handleDeleteTask(task),
      },
    ];
  };

  const renderTaskRow = (task: PluginTaskView) => {
    const running = task.lastStatus === 'running';
    const busy = busyTaskIds.has(task.id);
    const lastMessage = task.lastError || task.lastMessage;
    const nextRun = task.nextRunAt
      ? t('plugins.tasks.table.nextRun', {
        time: formatTaskTimestamp(task.nextRunAt, i18n.language),
      })
      : t('plugins.tasks.table.noNextRun');
    return (
      <div className={styles.taskTableRow} key={task.id}>
        <div className={styles.taskMainCell}>
          <div className={styles.taskTitleRow}>
            <button
              type="button"
              className={styles.taskNameButton}
              title={task.name}
              onClick={() => setConfigTarget({ kind: 'edit', task })}
            >
              {task.name}
            </button>
            <span className={`${styles.sourcePill} ${taskSourcePillClass(task.source)}`}>
              {taskSourceLabel(task.source, t)}
            </span>
            <span className={styles.runnerPill}>{taskRunnerLabel(task.runner, t)}</span>
          </div>
          <div className={styles.taskMeta} title={taskTargetName(task)}>
            {taskTargetName(task)}
          </div>
          {renderStatusChips(task)}
        </div>
        <div className={styles.scheduleCell}>
          <span className={styles.cellPrimary}>
            {formatTaskScheduleSummary(task.schedule, t)}
          </span>
          <span className={styles.cellMeta}>{nextRun}</span>
        </div>
        <div className={styles.lastRunCell}>
          <div className={styles.lastRunTop}>
            <span className={`${styles.statusPill} ${taskStatusPillClass(task.lastStatus)}`}>
              {taskStatusLabel(task.lastStatus, t)}
            </span>
            {(task.consecutiveFailures ?? 0) > 0 ? (
              <span
                className={styles.failureStreakPill}
                title={t('plugins.tasks.table.consecutiveFailures', {
                  count: task.consecutiveFailures,
                })}
              >
                {t('plugins.tasks.table.consecutiveFailures', {
                  count: task.consecutiveFailures,
                })}
              </span>
            ) : null}
            {task.lastDurationMs !== null ? (
              <span className={styles.cellMeta}>{formatTaskDuration(task.lastDurationMs)}</span>
            ) : null}
          </div>
          {lastMessage ? (
            <span
              className={task.lastError ? styles.lastMessageError : styles.lastMessage}
              title={lastMessage}
            >
              {lastMessage}
            </span>
          ) : (
            <span className={styles.cellMuted}>{t('plugins.tasks.table.neverRun')}</span>
          )}
        </div>
        <div className={styles.enableCell}>
          <AppSwitch
            size="md"
            checked={task.enabled}
            disabled={busy}
            ariaLabel={t('plugins.tasks.table.enabled')}
            onChange={(checked) => void handleToggleTask(task, checked)}
          />
        </div>
        <div className={styles.actionsCell}>
          <Tooltip title={running ? t('plugins.tasks.actions.stop') : t('plugins.tasks.actions.run')}>
            <button
              type="button"
              className={styles.rowIconButton}
              disabled={busy}
              aria-label={running ? t('plugins.tasks.actions.stop') : t('plugins.tasks.actions.run')}
              onClick={() => void (running ? handleStopTask(task) : handleRunTask(task))}
            >
              {busy
                ? <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                : running
                  ? <Square size={13} aria-hidden="true" />
                  : <Play size={14} aria-hidden="true" />}
            </button>
          </Tooltip>
          <Tooltip title={t('plugins.tasks.actions.configure')}>
            <button
              type="button"
              className={styles.rowIconButton}
              aria-label={t('plugins.tasks.actions.configure')}
              onClick={() => setConfigTarget({ kind: 'edit', task })}
            >
              <Settings2 size={14} aria-hidden="true" />
            </button>
          </Tooltip>
          <Tooltip title={t('plugins.tasks.actions.runs')}>
            <button
              type="button"
              className={styles.rowIconButton}
              aria-label={t('plugins.tasks.actions.runs')}
              onClick={() => setRunsTask(task)}
            >
              <ListChecks size={14} aria-hidden="true" />
            </button>
          </Tooltip>
          <Dropdown menu={{ items: taskMenuItems(task) }} trigger={['click']}>
            <button
              type="button"
              className={styles.rowIconButton}
              aria-label={t('plugins.tasks.actions.more')}
            >
              <MoreHorizontal size={14} aria-hidden="true" />
            </button>
          </Dropdown>
        </div>
      </div>
    );
  };

  const renderScriptRow = (script: PluginTaskScript) => {
    const busy = busyScriptIds.has(script.id);
    const domains = script.domains ?? [];
    const instances = instanceCountByScript.get(script.id) ?? 0;
    return (
      <div className={styles.scriptTableRow} key={script.id}>
        <div className={styles.scriptMainCell}>
          <div className={styles.scriptTitleRow}>
            <span className={styles.scriptName} title={script.name}>{script.name}</span>
            {script.enabled === false ? (
              <span className={styles.scriptDisabledPill}>{t('plugins.tasks.scripts.disabled')}</span>
            ) : null}
          </div>
          <div className={styles.scriptMeta}>
            <span className={styles.mono}>{script.id}</span>
            <span>·</span>
            <span>v{script.version || '0.1.0'}</span>
          </div>
          <div className={styles.permissionRow}>
            {domains.length > 0 ? (
              <span className={styles.permissionPill}>
                {t('plugins.tasks.scripts.domainCount', { count: domains.length })}
              </span>
            ) : (
              <span className={styles.permissionPillMuted}>
                {t('plugins.tasks.scripts.noDomains')}
              </span>
            )}
            {script.declaresNotify ? (
              <span className={styles.permissionPill}>
                {t('plugins.tasks.scripts.notifyCapability')}
              </span>
            ) : null}
          </div>
        </div>
        <div className={styles.scheduleCell}>
          <span className={styles.cellPrimary}>
            {script.defaultSchedule
              ? formatTaskScheduleSummary(script.defaultSchedule, t)
              : t('plugins.tasks.scripts.noSchedule')}
          </span>
        </div>
        <div className={styles.instanceCell}>
          {instances > 0 ? (
            <Tooltip title={t('plugins.tasks.scripts.viewInstances')}>
              <button
                type="button"
                className={styles.instanceButton}
                aria-label={t('plugins.tasks.scripts.viewInstances')}
                onClick={() => handleViewScriptInstances(script)}
              >
                <span className={styles.instanceCount}>{instances}</span>
                <span className={styles.cellMeta}>{t('plugins.tasks.scripts.instancesUnit')}</span>
              </button>
            </Tooltip>
          ) : (
            <>
              <span className={styles.instanceCount}>{instances}</span>
              <span className={styles.cellMeta}>{t('plugins.tasks.scripts.instancesUnit')}</span>
            </>
          )}
        </div>
        <div className={styles.enableCell}>
          <AppSwitch
            size="md"
            checked={script.enabled !== false}
            disabled={busy}
            ariaLabel={t('plugins.tasks.table.enabled')}
            onChange={(checked) => void handleToggleScript(script, { enabled: checked })}
          />
        </div>
        <div className={styles.enableCell}>
          <Tooltip title={!script.declaresNotify
            ? t('plugins.tasks.scripts.notifyUnavailable')
            : undefined}
          >
            <span>
              <AppSwitch
                size="md"
                checked={Boolean(script.notifyAllowed)}
                disabled={busy || !script.declaresNotify}
                ariaLabel={t('plugins.tasks.table.notify')}
                onChange={(checked) => void handleToggleScript(script, { notifyAllowed: checked })}
              />
            </span>
          </Tooltip>
        </div>
        <div className={styles.actionsCell}>
          <Tooltip title={t('plugins.tasks.actions.newTask')}>
            <button
              type="button"
              className={styles.rowIconButton}
              aria-label={t('plugins.tasks.actions.newTask')}
              onClick={() => openNewTask(script)}
            >
              <Plus size={14} aria-hidden="true" />
            </button>
          </Tooltip>
          <Tooltip title={t('plugins.tasks.actions.editScript')}>
            <button
              type="button"
              className={styles.rowIconButton}
              aria-label={t('plugins.tasks.actions.editScript')}
              onClick={() => handleEditScript(script)}
            >
              <Pencil size={14} aria-hidden="true" />
            </button>
          </Tooltip>
          <Tooltip title={t('plugins.tasks.actions.exportScript')}>
            <button
              type="button"
              className={styles.rowIconButton}
              aria-label={t('plugins.tasks.actions.exportScript')}
              onClick={() => void handleExportScript(script)}
            >
              <Download size={14} aria-hidden="true" />
            </button>
          </Tooltip>
          <Tooltip title={t('plugins.tasks.scripts.delete')}>
            <button
              type="button"
              className={styles.rowIconButton}
              aria-label={t('plugins.tasks.scripts.delete')}
              onClick={() => handleDeleteScript(script)}
            >
              <Trash2 size={14} aria-hidden="true" />
            </button>
          </Tooltip>
        </div>
      </div>
    );
  };

  const renderNewTaskControl = (
    variant: 'primary' | 'secondary',
    label = t('plugins.tasks.actions.newTask'),
  ) => {
    const className = variant === 'primary'
      ? `${styles.actionButton} ${styles.actionButtonPrimary}`
      : styles.actionButton;
    const button = (
      <button
        type="button"
        className={className}
        onClick={enabledScripts.length === 0
          ? handleEmptyNewTask
          : enabledScripts.length === 1
            ? () => openNewTask(enabledScripts[0])
            : undefined}
      >
        <Plus size={14} aria-hidden="true" />
        <span>{label}</span>
      </button>
    );
    if (enabledScripts.length <= 1) return button;
    return (
      <Dropdown
        trigger={['click']}
        menu={{
          items: enabledScripts.map((script) => ({
            key: script.id,
            label: script.name,
            onClick: () => openNewTask(script),
          })),
        }}
      >
        {button}
      </Dropdown>
    );
  };

  const firstFailure = loading ? null : loadError;
  const searchPlaceholder = subview === 'instances'
    ? t('plugins.tasks.filters.taskSearchPlaceholder')
    : t('plugins.tasks.filters.scriptSearchPlaceholder');

  return (
    <div className={styles.view}>
      <div className={styles.pageHeader}>
        <div className={styles.pageHeading}>
          <h2 className={styles.pageTitle}>{t('plugins.tasks.title')}</h2>
          <p className={styles.pageSubtitle}>{t('plugins.tasks.subtitle')}</p>
        </div>
        <div className={styles.headerActions}>
          <button
            type="button"
            className={styles.actionButton}
            onClick={() => setNotifyOpen(true)}
          >
            <Bell size={14} aria-hidden="true" />
            <span>{t('plugins.tasks.actions.notify')}</span>
          </button>
          <button
            type="button"
            className={styles.actionButton}
            onClick={handleWriteScript}
          >
            <FileCode2 size={14} aria-hidden="true" />
            <span>{t('plugins.tasks.actions.writeScript')}</span>
          </button>
          {renderNewTaskControl('primary')}
          <Tooltip title={t('plugins.tasks.actions.refresh')}>
            <button
              type="button"
              className={styles.iconButton}
              aria-label={t('plugins.tasks.actions.refresh')}
              onClick={() => void handleRefresh()}
              disabled={refreshing}
            >
              <RefreshCw
                size={15}
                className={refreshing ? styles.spin : undefined}
                aria-hidden="true"
              />
            </button>
          </Tooltip>
        </div>
      </div>

      <div className={styles.filterBar}>
        <SegmentedTabs
          value={subview}
          ariaLabel={t('plugins.tasks.title')}
          options={[
            {
              value: 'instances',
              label: t('plugins.tasks.tabs.instances'),
              count: tasks.length,
            },
            {
              value: 'scripts',
              label: t('plugins.tasks.tabs.scripts'),
              count: scripts.length,
            },
          ]}
          onChange={(nextSubview) => {
            setSubview(nextSubview);
            setQuery('');
            setSourceFilter('all');
            setStatusFilter('all');
          }}
        />
        <AppSearchInput
          className={styles.searchInput}
          placeholder={searchPlaceholder}
          ariaLabel={searchPlaceholder}
          clearLabel={t('common.clearSearch')}
          value={query}
          onChange={setQuery}
        />
        {subview === 'instances' ? (
          <>
            <Select
              className={styles.filterSelect}
              value={sourceFilter}
              popupMatchSelectWidth={false}
              options={[
                { value: 'all', label: t('plugins.tasks.filters.allSources') },
                { value: 'script', label: t('plugins.tasks.source.script') },
                { value: 'manifest', label: t('plugins.tasks.source.manifest') },
                { value: 'dynamic', label: t('plugins.tasks.source.dynamic') },
              ]}
              onChange={(value) => setSourceFilter(value as TaskSourceFilter)}
            />
            <Select
              className={styles.filterSelect}
              value={statusFilter}
              popupMatchSelectWidth={false}
              options={[
                { value: 'all', label: t('plugins.tasks.filters.allStatuses') },
                { value: 'enabled', label: t('plugins.tasks.filters.enabled') },
                { value: 'running', label: t('plugins.tasks.status.running') },
                { value: 'error', label: t('plugins.tasks.filters.error') },
              ]}
              onChange={(value) => setStatusFilter(value as TaskStatusFilter)}
            />
          </>
        ) : (
          <button
            type="button"
            className={styles.actionButton}
            onClick={handleImportScript}
          >
            <Upload size={14} aria-hidden="true" />
            <span>{t('plugins.tasks.actions.importScript')}</span>
          </button>
        )}
        <span className={styles.summaryText}>
          {subview === 'instances'
            ? t('plugins.tasks.summary.instances', {
              shown: filteredTasks.length,
              total: tasks.length,
            })
            : t('plugins.tasks.summary.scripts', {
              shown: filteredScripts.length,
              total: scripts.length,
            })}
        </span>
      </div>

      {firstFailure ? (
        <div className={styles.noticeWarning} role="alert">
          <span className={styles.noticeText}>
            {t('plugins.tasks.loadFailed', { error: firstFailure })}
          </span>
          <button type="button" className={styles.textButton} onClick={() => void handleRefresh()}>
            {t('plugins.tasks.actions.retry')}
          </button>
        </div>
      ) : null}

      {loading ? (
        <div className={styles.loading}>
          <Spin size="small" />
          <span>{t('plugins.tasks.loading')}</span>
        </div>
      ) : subview === 'instances' ? (
        tasks.length === 0 ? (
          <div className={styles.empty}>
            <span className={styles.emptyIcon}>
              <Clock size={20} aria-hidden="true" />
            </span>
            <div className={styles.emptyTitle}>{t('plugins.tasks.empty.tasksTitle')}</div>
            <p className={styles.emptyDesc}>{t('plugins.tasks.empty.tasksDesc')}</p>
            <div className={styles.emptyActions}>
              {renderNewTaskControl('secondary')}
              <button
                type="button"
                className={styles.actionButton}
                onClick={() => setSubview('scripts')}
              >
                {t('plugins.tasks.empty.viewScripts')}
              </button>
              <button
                type="button"
                className={styles.textButton}
                onClick={handleImportScript}
              >
                <Upload size={13} aria-hidden="true" />
                <span>{t('plugins.tasks.actions.importScript')}</span>
              </button>
            </div>
          </div>
        ) : (
          <div className={styles.tableScroll} role="region" aria-label={t('plugins.tasks.tabs.instances')}>
            <div className={styles.taskTableHeader}>
              <span>{t('plugins.tasks.table.task')}</span>
              <span>{t('plugins.tasks.table.schedule')}</span>
              <span>{t('plugins.tasks.table.lastRun')}</span>
              <span>{t('plugins.tasks.table.enabled')}</span>
              <span>{t('plugins.tasks.table.actions')}</span>
            </div>
            {filteredTasks.length === 0 ? (
              <div className={styles.inlineEmpty}>{t('plugins.tasks.empty.filteredTasks')}</div>
            ) : filteredTasks.map(renderTaskRow)}
          </div>
        )
      ) : scripts.length === 0 ? (
        <div className={styles.empty}>
          <span className={styles.emptyIcon}>
            <FileCode2 size={20} aria-hidden="true" />
          </span>
          <div className={styles.emptyTitle}>{t('plugins.tasks.empty.scriptsTitle')}</div>
          <p className={styles.emptyDesc}>{t('plugins.tasks.empty.scriptsDesc')}</p>
          <div className={styles.emptyActions}>
            <button
              type="button"
              className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
              onClick={handleImportScript}
            >
              <Upload size={14} aria-hidden="true" />
              <span>{t('plugins.tasks.actions.importScript')}</span>
            </button>
            <button
              type="button"
              className={styles.actionButton}
              onClick={handleWriteScript}
            >
              <FileCode2 size={14} aria-hidden="true" />
              <span>{t('plugins.tasks.actions.writeScript')}</span>
            </button>
          </div>
        </div>
      ) : (
        <div className={styles.tableScroll} role="region" aria-label={t('plugins.tasks.tabs.scripts')}>
          <div className={styles.scriptTableHeader}>
            <span>{t('plugins.tasks.table.script')}</span>
            <span>{t('plugins.tasks.table.defaultSchedule')}</span>
            <span>{t('plugins.tasks.table.instances')}</span>
            <span>{t('plugins.tasks.table.enabled')}</span>
            <span>{t('plugins.tasks.table.notify')}</span>
            <span>{t('plugins.tasks.table.actions')}</span>
          </div>
          {filteredScripts.length === 0 ? (
            <div className={styles.inlineEmpty}>{t('plugins.tasks.empty.filteredScripts')}</div>
          ) : filteredScripts.map(renderScriptRow)}
        </div>
      )}

      <TaskConfigDrawer
        open={Boolean(configTarget)}
        target={configTarget}
        scripts={scripts}
        installedPlugins={installedPlugins}
        onClose={() => setConfigTarget(null)}
        onSaved={handleConfigSaved}
      />
      <TaskRunsDrawer
        open={Boolean(runsTask)}
        task={runsTask}
        onClose={() => setRunsTask(null)}
      />
      <TaskNotifyModal
        open={notifyOpen}
        onClose={() => setNotifyOpen(false)}
      />
      <TaskScriptEditorModal
        open={scriptEditorOpen}
        script={scriptEditorTarget}
        relatedTasks={scriptEditorTarget
          ? tasks.filter((task) => task.scriptId === scriptEditorTarget.id)
          : []}
        onOpenTaskConfig={(task) => {
          setScriptEditorOpen(false);
          setScriptEditorTarget(null);
          setConfigTarget({ kind: 'edit', task });
        }}
        onClose={() => {
          setScriptEditorOpen(false);
          setScriptEditorTarget(null);
        }}
        onSaved={(saved, createdTask) => void handleScriptEditorSaved(saved, createdTask)}
      />
      <TaskScriptImportModal
        open={scriptImportOpen}
        onClose={() => setScriptImportOpen(false)}
        onImported={(imported) => void handleScriptImported(imported)}
      />
    </div>
  );
};

export default PluginTasksView;
