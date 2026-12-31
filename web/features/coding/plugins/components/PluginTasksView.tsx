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
  DndContext,
  closestCenter,
  KeyboardSensor,
  PointerSensor,
  useSensor,
  useSensors,
  type DragEndEvent,
} from '@dnd-kit/core';
import {
  SortableContext,
  sortableKeyboardCoordinates,
  useSortable,
  verticalListSortingStrategy,
} from '@dnd-kit/sortable';
import { restrictToVerticalAxis } from '@dnd-kit/modifiers';
import { CSS } from '@dnd-kit/utilities';
import {
  Bell,
  Check,
  Clock,
  Copy,
  Download,
  Eraser,
  FileCode2,
  Globe,
  GripVertical,
  ListChecks,
  Loader2,
  MoreHorizontal,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  Settings2,
  ShieldCheck,
  Square,
  Trash2,
  TriangleAlert,
  Upload,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { AppSearchInput } from '@/components/common/AppInput';
import { AppSwitch } from '@/components/common/AppSwitch';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import {
  ResizableGridHeaderCell,
  useResizableColumns,
} from '@/components/common/TableColumnResize';
import { useProxyProfiles } from '@/features/settings/hooks/useProxyProfiles';
import { isWebRuntime } from '@/platform/runtimeCapabilities';
import {
  clearPluginTaskBrowser,
  deletePluginTask,
  deleteTaskScript,
  duplicatePluginTask,
  exportTaskScript,
  getPluginSettings,
  listPluginTasks,
  listTaskScripts,
  openPluginTaskBrowser,
  patchPluginTask,
  patchTaskScript,
  runPluginTask,
  runPluginTaskAction,
  setPluginTaskSort,
  setPluginTaskTemplateSort,
  stopPluginTask,
  type InstalledPluginRecord,
  type PluginListSortState,
  type PluginTaskScript,
  type PluginTaskSource,
  type PluginTaskView,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import { normalizePluginOrderIds, reorderIdsByDrag } from '../utils/listSortHelpers';
import {
  TASK_INSTANCES_COLUMN_SPECS,
  TASK_SCRIPTS_COLUMN_SPECS,
  buildTaskInstancesTableGridLayout,
  buildTaskScriptsTableGridLayout,
  canDeletePluginTask,
  collectManifestTaskTemplates,
  collectTemplateScriptItems,
  countManifestTaskInstances,
  filterManifestTaskTemplates,
  filterScheduledTasks,
  filterTaskScripts,
  formatTaskDuration,
  formatTaskProxyBadge,
  formatTaskScheduleSummary,
  formatTaskTimestamp,
  manifestTaskItemKey,
  normalizeTaskListSortMode,
  resolveTaskBrowserEntryUrl,
  resolveTaskFieldsAndActions,
  scriptTaskItemKey,
  selectTaskRowStatusChips,
  sortTaskInstances,
  taskHasAction,
  taskRunnerLabel,
  taskSourceLabel,
  taskStatusLabel,
  taskSupportsBrowserCapture,
  type ManifestTaskTemplate,
  type PendingNewPluginTask,
  type TaskInstancesColumnKey,
  type TaskListSortMode,
  type TaskScriptsColumnKey,
  type TaskSourceFilter,
  type TaskStatusFilter,
} from '../utils/taskHelpers';
import TaskBrowserSessionModal, {
  type TaskBrowserChangedPayload,
} from './TaskBrowserSessionModal';
import TaskCfSolveModal from './TaskCfSolveModal';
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
  /** One-shot request from the installed-plugins card to open the new-task drawer. */
  pendingNewTask?: PendingNewPluginTask | null;
  onPendingNewTaskConsumed?: () => void;
}

type Subview = 'instances' | 'scripts';

const TEMPLATE_ICON_URL_PATTERN = /^(data:|https?:\/\/)/i;

const INSTANCES_COLUMN_WIDTHS_STORAGE_KEY = 'ai-toolbox:plugin-tasks-instances:column-widths';
const SCRIPTS_COLUMN_WIDTHS_STORAGE_KEY = 'ai-toolbox:plugin-tasks-scripts:column-widths';

const resolveTemplateIconUrl = (icon: string | undefined): string | null => {
  const trimmed = (icon ?? '').trim();
  return TEMPLATE_ICON_URL_PATTERN.test(trimmed) ? trimmed : null;
};

interface SortableTaskRowProps {
  rowId: string;
  draggable: boolean;
  dragHandleLabel: string;
  rowClassName: string;
  rowStyle?: React.CSSProperties;
  children: (dragHandle: React.ReactNode) => React.ReactNode;
}

/** One draggable task or template/script row; only the 28px handle starts a drag. */
const SortableTaskRow: React.FC<SortableTaskRowProps> = ({
  rowId,
  draggable,
  dragHandleLabel,
  rowClassName,
  rowStyle,
  children,
}) => {
  const {
    attributes,
    listeners,
    setNodeRef,
    setActivatorNodeRef,
    transform,
    transition,
    isDragging,
  } = useSortable({
    id: rowId,
    disabled: { draggable: !draggable, droppable: !draggable },
  });

  return (
    <div
      ref={setNodeRef}
      className={`${rowClassName}${isDragging ? ` ${styles.tableRowDragging}` : ''}`}
      style={{
        ...rowStyle,
        transform: CSS.Transform.toString(transform),
        transition,
      }}
    >
      {children(
        <button
          ref={setActivatorNodeRef}
          type="button"
          className={styles.rowDragHandle}
          aria-label={dragHandleLabel}
          disabled={!draggable}
          onClick={(event) => event.stopPropagation()}
          {...attributes}
          {...listeners}
        >
          <GripVertical size={14} aria-hidden="true" />
        </button>,
      )}
    </div>
  );
};

const PluginTasksView: React.FC<PluginTasksViewProps> = ({
  active,
  installedPlugins,
  refreshKey,
  onCountChange,
  pendingNewTask = null,
  onPendingNewTaskConsumed,
}) => {
  const { t, i18n } = useTranslation();
  const { message, modal } = App.useApp();
  const {
    profiles: proxyProfiles,
    loading: proxyProfilesLoading,
    loadFailed: proxyProfilesLoadFailed,
  } = useProxyProfiles(active);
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
  const [browserModal, setBrowserModal] = React.useState<{
    taskId: string;
    taskName: string;
    webMode?: boolean;
    siteUrl?: string | null;
    refreshActionId?: string | null;
  } | null>(null);
  const [cfSolveOpen, setCfSolveOpen] = React.useState(false);
  const [notifyOpen, setNotifyOpen] = React.useState(false);
  const [scriptEditorOpen, setScriptEditorOpen] = React.useState(false);
  const [scriptEditorTarget, setScriptEditorTarget] = React.useState<PluginTaskScript | null>(null);
  const [scriptImportOpen, setScriptImportOpen] = React.useState(false);
  const [busyTaskIds, setBusyTaskIds] = React.useState<Set<string>>(() => new Set());
  const [busyScriptIds, setBusyScriptIds] = React.useState<Set<string>>(() => new Set());
  const [taskSortMode, setTaskSortMode] = React.useState<TaskListSortMode>('default');
  const [taskOrder, setTaskOrder] = React.useState<string[]>([]);
  const [taskTemplateSortMode, setTaskTemplateSortMode] = React.useState<TaskListSortMode>('default');
  const [taskTemplateOrder, setTaskTemplateOrder] = React.useState<string[]>([]);
  const [instancesReorderMode, setInstancesReorderMode] = React.useState(false);
  const [scriptsReorderMode, setScriptsReorderMode] = React.useState(false);
  const loadSequenceRef = React.useRef(0);
  const eventTimerRef = React.useRef<number | null>(null);
  const onCountChangeRef = React.useRef(onCountChange);
  const consumedPendingTaskSeqRef = React.useRef<number | null>(null);
  const onPendingNewTaskConsumedRef = React.useRef(onPendingNewTaskConsumed);
  const taskSortRequestSeqRef = React.useRef(0);
  const taskTemplateSortRequestSeqRef = React.useRef(0);
  const taskSortSavingRef = React.useRef(false);
  const taskTemplateSortSavingRef = React.useRef(false);
  const taskSensors = useSensors(
    useSensor(PointerSensor, { activationConstraint: { distance: 5 } }),
    useSensor(KeyboardSensor, { coordinateGetter: sortableKeyboardCoordinates }),
  );
  const {
    columnWidths: taskInstanceColumnWidths,
    resizingKey: resizingTaskInstanceColumn,
    startResize: startTaskInstanceResize,
    resetColumnWidth: resetTaskInstanceColumnWidth,
  } = useResizableColumns<TaskInstancesColumnKey>({
    storageKey: INSTANCES_COLUMN_WIDTHS_STORAGE_KEY,
    specs: TASK_INSTANCES_COLUMN_SPECS,
  });
  const {
    columnWidths: taskScriptColumnWidths,
    resizingKey: resizingTaskScriptColumn,
    startResize: startTaskScriptResize,
    resetColumnWidth: resetTaskScriptColumnWidth,
  } = useResizableColumns<TaskScriptsColumnKey>({
    storageKey: SCRIPTS_COLUMN_WIDTHS_STORAGE_KEY,
    specs: TASK_SCRIPTS_COLUMN_SPECS,
  });

  React.useEffect(() => {
    onCountChangeRef.current = onCountChange;
  }, [onCountChange]);

  React.useEffect(() => {
    onPendingNewTaskConsumedRef.current = onPendingNewTaskConsumed;
  }, [onPendingNewTaskConsumed]);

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
    const taskSortSeqAtStart = taskSortRequestSeqRef.current;
    const taskTemplateSortSeqAtStart = taskTemplateSortRequestSeqRef.current;
    const [taskResult, scriptResult, settingsResult] = await Promise.allSettled([
      listPluginTasks(),
      listTaskScripts(),
      getPluginSettings(),
    ]);
    if (loadSequenceRef.current !== sequence) return false;
    let failure: unknown = null;
    if (taskResult.status === 'fulfilled') {
      setTasks(taskResult.value);
      onCountChangeRef.current?.(taskResult.value.length);
    } else {
      failure = taskResult.reason;
    }
    if (scriptResult.status === 'fulfilled') {
      setScripts(scriptResult.value);
    } else if (failure === null) {
      failure = scriptResult.reason;
    }
    if (settingsResult.status === 'fulfilled') {
      // Skip a list whose local sort changed or is still saving so a stale
      // settings snapshot never rolls back the optimistic order.
      const settings = settingsResult.value;
      if (
        taskSortSeqAtStart === taskSortRequestSeqRef.current
        && !taskSortSavingRef.current
      ) {
        setTaskSortMode(normalizeTaskListSortMode(settings.taskSortMode));
        setTaskOrder(normalizePluginOrderIds(settings.taskOrder));
      }
      if (
        taskTemplateSortSeqAtStart === taskTemplateSortRequestSeqRef.current
        && !taskTemplateSortSavingRef.current
      ) {
        setTaskTemplateSortMode(normalizeTaskListSortMode(settings.taskTemplateSortMode));
        setTaskTemplateOrder(normalizePluginOrderIds(settings.taskTemplateOrder));
      }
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

  React.useEffect(() => {
    let disposed = false;
    let stop: (() => void) | null = null;
    listen<TaskBrowserChangedPayload>('plugin-tasks-browser-changed', (event) => {
      if (disposed) return;
      const payload = event.payload;
      if (!payload) return;
      if (!payload.open) {
        setBrowserModal((current) => (
          current?.taskId === payload.taskId ? null : current
        ));
      }
      if (payload.captured) {
        if (payload.success) {
          message.success(
            payload.message || t('plugins.tasks.toast.browserSyncSuccess'),
          );
        } else {
          message.error(
            payload.error
            || payload.message
            || t('plugins.tasks.toast.browserSyncFailed'),
          );
        }
        void loadAll(true);
      }
    }).then((unlisten) => {
      if (disposed) unlisten();
      else stop = unlisten;
    }).catch(() => {
      // The desktop event bridge is optional in browser previews.
    });
    return () => {
      disposed = true;
      stop?.();
    };
  }, [loadAll, message, t]);

  // Keep an open config drawer on the latest task snapshot (for example after
  // a browser capture updated `savedSecrets` or `values`). Only replace the
  // snapshot when persisted data changed so polling never resets form state.
  React.useEffect(() => {
    setConfigTarget((current) => {
      if (current?.kind !== 'edit') return current;
      const latest = tasks.find((task) => task.id === current.task.id);
      if (!latest) return current;
      const changed = latest.updatedAt !== current.task.updatedAt
        || JSON.stringify(latest.savedSecrets) !== JSON.stringify(current.task.savedSecrets)
        || JSON.stringify(latest.values) !== JSON.stringify(current.task.values)
        || JSON.stringify(latest.statusSummary) !== JSON.stringify(current.task.statusSummary);
      return changed ? { ...current, task: latest } : current;
    });
  }, [tasks]);

  const hasRunningTask = tasks.some((task) => task.lastStatus === 'running');
  const desktopRuntime = !isWebRuntime();

  React.useEffect(() => {
    if (!active || !hasRunningTask) return undefined;
    const timer = window.setInterval(() => {
      void loadAll(true);
    }, 2000);
    return () => window.clearInterval(timer);
  }, [active, hasRunningTask, loadAll]);

  const enabledScripts = scripts.filter((script) => script.enabled !== false);
  const manifestTemplates = React.useMemo(() => (
    collectManifestTaskTemplates(installedPlugins, i18n.language)
  ), [installedPlugins, i18n.language]);
  const filteredTasks = React.useMemo(() => (
    filterScheduledTasks(tasks, query, sourceFilter, statusFilter)
  ), [query, sourceFilter, statusFilter, tasks]);
  const filteredManifestTemplates = React.useMemo(() => (
    filterManifestTaskTemplates(manifestTemplates, query)
  ), [manifestTemplates, query]);
  const filteredScripts = React.useMemo(() => (
    filterTaskScripts(scripts, query)
  ), [query, scripts]);
  const orderedFilteredTasks = React.useMemo(() => (
    sortTaskInstances(filteredTasks, taskSortMode, taskOrder)
  ), [filteredTasks, taskOrder, taskSortMode]);
  const filteredTemplateScriptItems = React.useMemo(() => (
    collectTemplateScriptItems(
      filteredManifestTemplates,
      filteredScripts,
      taskTemplateSortMode,
      taskTemplateOrder,
    )
  ), [
    filteredManifestTemplates,
    filteredScripts,
    taskTemplateSortMode,
    taskTemplateOrder,
  ]);
  const instanceCountByScript = React.useMemo(() => {
    const counts = new Map<string, number>();
    for (const task of tasks) {
      if (!task.scriptId) continue;
      counts.set(task.scriptId, (counts.get(task.scriptId) ?? 0) + 1);
    }
    return counts;
  }, [tasks]);
  const manifestInstanceCountByKey = React.useMemo(() => {
    const counts = new Map<string, number>();
    for (const template of manifestTemplates) {
      counts.set(
        template.key,
        countManifestTaskInstances(tasks, template.plugin.id, template.manifestTask.id),
      );
    }
    return counts;
  }, [manifestTemplates, tasks]);

  const reorderMode = subview === 'instances' ? instancesReorderMode : scriptsReorderMode;
  const sortableItemCount = subview === 'instances'
    ? tasks.length
    : manifestTemplates.length + scripts.length;
  const canReorder = sortableItemCount > 1;
  const showReorderControls = reorderMode && canReorder;
  const currentSortMode = subview === 'instances' ? taskSortMode : taskTemplateSortMode;
  const instancesTableGridLayout = React.useMemo(
    () => buildTaskInstancesTableGridLayout(showReorderControls, taskInstanceColumnWidths),
    [showReorderControls, taskInstanceColumnWidths],
  );
  const scriptsTableGridLayout = React.useMemo(
    () => buildTaskScriptsTableGridLayout(showReorderControls, taskScriptColumnWidths),
    [showReorderControls, taskScriptColumnWidths],
  );
  const instancesGridStyle: React.CSSProperties = {
    gridTemplateColumns: instancesTableGridLayout.gridTemplateColumns,
    minWidth: instancesTableGridLayout.minWidth,
  };
  const scriptsGridStyle: React.CSSProperties = {
    gridTemplateColumns: scriptsTableGridLayout.gridTemplateColumns,
    minWidth: scriptsTableGridLayout.minWidth,
  };

  React.useEffect(() => {
    if (!active) {
      setInstancesReorderMode(false);
      setScriptsReorderMode(false);
      return;
    }
    if (subview === 'instances' && instancesReorderMode && tasks.length <= 1) {
      setInstancesReorderMode(false);
    }
    if (
      subview === 'scripts'
      && scriptsReorderMode
      && manifestTemplates.length + scripts.length <= 1
    ) {
      setScriptsReorderMode(false);
    }
  }, [
    active,
    instancesReorderMode,
    manifestTemplates.length,
    scripts.length,
    scriptsReorderMode,
    subview,
    tasks.length,
  ]);

  // The installed-plugins card hands over a one-shot request to open the
  // new-manifest drawer; consume each `seq` exactly once and always clear it,
  // even when the plugin or task no longer exists.
  React.useEffect(() => {
    if (!active || !pendingNewTask) return;
    if (consumedPendingTaskSeqRef.current === pendingNewTask.seq) return;
    consumedPendingTaskSeqRef.current = pendingNewTask.seq;
    const plugin = installedPlugins.find((item) => item.id === pendingNewTask.pluginId);
    const manifestTask = plugin?.tasks?.find((item) => item.id === pendingNewTask.taskId);
    if (plugin && manifestTask) {
      setSubview('instances');
      setQuery('');
      setSourceFilter('all');
      setStatusFilter('all');
      setConfigTarget({ kind: 'new-manifest', plugin, manifestTask });
    }
    onPendingNewTaskConsumedRef.current?.();
  }, [active, installedPlugins, pendingNewTask]);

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
      onCountChangeRef.current?.(next.length);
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

  const handleOpenBrowser = async (task: PluginTaskView) => {
    try {
      const status = await openPluginTaskBrowser(task.id);
      if (!status.supported) {
        message.error(t('plugins.tasks.browser.unsupported'));
        return;
      }
      setBrowserModal({ taskId: task.id, taskName: task.name });
    } catch (error) {
      message.error(
        t('plugins.tasks.toast.browserOpenFailed', { error: formatPluginError(error) }),
      );
    }
  };

  // Web/Docker: `window.open` must run synchronously inside the click handler
  // before any state update or `await`, otherwise browsers block the popup.
  const handleOpenWebBrowser = (task: PluginTaskView) => {
    const siteUrl = resolveTaskBrowserEntryUrl(task, scripts, installedPlugins);
    if (!siteUrl) {
      message.error(t('plugins.tasks.browser.webMissingUrl'));
      return;
    }
    window.open(siteUrl, '_blank', 'noopener,noreferrer');
    setBrowserModal({
      taskId: task.id,
      taskName: task.name,
      webMode: true,
      siteUrl,
      refreshActionId: taskHasAction(task, 'check_status', scripts, installedPlugins)
        ? 'check_status'
        : null,
    });
  };

  const handleCheckStatus = async (task: PluginTaskView) => {
    setTaskBusy(task.id, true);
    try {
      const result = await runPluginTaskAction(task.id, 'check_status');
      setTasks((current) => current.map((item) => (
        item.id === result.task.id ? result.task : item
      )));
      if (result.outcome.success) {
        message.success(
          result.outcome.message || t('plugins.tasks.toast.checkStatusSuccess'),
        );
      } else {
        message.error(
          result.outcome.error
          || result.outcome.message
          || t('plugins.tasks.toast.checkStatusFailed'),
        );
      }
    } catch (error) {
      message.error(
        t('plugins.tasks.toast.checkStatusError', { error: formatPluginError(error) }),
      );
    } finally {
      setTaskBusy(task.id, false);
      void loadAll(true);
    }
  };

  const handleClearBrowser = (task: PluginTaskView) => {
    modal.confirm({
      title: t('plugins.tasks.browser.clearConfirmTitle'),
      content: t('plugins.tasks.browser.clearConfirmContent', { name: task.name }),
      okText: t('plugins.tasks.actions.clearBrowser'),
      cancelText: t('plugins.tasks.config.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          await clearPluginTaskBrowser(task.id);
          message.success(t('plugins.tasks.browser.cleared'));
        } catch (error) {
          message.error(
            t('plugins.tasks.browser.clearFailed', { error: formatPluginError(error) }),
          );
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

  const handleViewTemplateInstances = (template: ManifestTaskTemplate) => {
    setSubview('instances');
    setSourceFilter('manifest');
    setStatusFilter('all');
    setQuery(template.plugin.displayName || template.plugin.id);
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
    onCountChangeRef.current?.(next.length);
  };

  const exitReorderMode = () => {
    if (subview === 'instances') setInstancesReorderMode(false);
    else setScriptsReorderMode(false);
  };

  const toggleReorderMode = () => {
    if (subview === 'instances') {
      if (tasks.length <= 1) return;
      setInstancesReorderMode((current) => !current);
    } else {
      if (manifestTemplates.length + scripts.length <= 1) return;
      setScriptsReorderMode((current) => !current);
    }
  };

  const applyTaskSortState = (state: PluginListSortState) => {
    setTaskSortMode(normalizeTaskListSortMode(state.sortMode));
    setTaskOrder(normalizePluginOrderIds(state.order));
  };

  const applyTaskTemplateSortState = (state: PluginListSortState) => {
    setTaskTemplateSortMode(normalizeTaskListSortMode(state.sortMode));
    setTaskTemplateOrder(normalizePluginOrderIds(state.order));
  };

  const handleTaskDragEnd = async (event: DragEndEvent) => {
    const { active: dragged, over } = event;
    if (!over || dragged.id === over.id || taskSortSavingRef.current) return;
    const fullOrderedIds = sortTaskInstances(tasks, taskSortMode, taskOrder)
      .map((task) => task.id);
    const nextOrder = reorderIdsByDrag(fullOrderedIds, String(dragged.id), String(over.id));
    if (!nextOrder) return;
    const previous = { sortMode: taskSortMode, order: taskOrder };
    const seq = taskSortRequestSeqRef.current + 1;
    taskSortRequestSeqRef.current = seq;
    taskSortSavingRef.current = true;
    setTaskSortMode('custom');
    setTaskOrder(nextOrder);
    try {
      const saved = await setPluginTaskSort({ sortMode: 'custom', order: nextOrder });
      if (seq !== taskSortRequestSeqRef.current) return;
      applyTaskSortState(saved);
    } catch (error) {
      if (seq !== taskSortRequestSeqRef.current) return;
      setTaskSortMode(previous.sortMode);
      setTaskOrder(previous.order);
      message.error(t('plugins.tasks.sort.reorderFailed', { error: formatPluginError(error) }));
    } finally {
      taskSortSavingRef.current = false;
    }
  };

  const handleResetTaskSort = async () => {
    if (taskSortSavingRef.current) return;
    const previous = { sortMode: taskSortMode, order: taskOrder };
    const seq = taskSortRequestSeqRef.current + 1;
    taskSortRequestSeqRef.current = seq;
    taskSortSavingRef.current = true;
    setTaskSortMode('default');
    setTaskOrder([]);
    try {
      const saved = await setPluginTaskSort({ sortMode: 'default', order: [] });
      if (seq !== taskSortRequestSeqRef.current) return;
      applyTaskSortState(saved);
      setInstancesReorderMode(false);
    } catch (error) {
      if (seq !== taskSortRequestSeqRef.current) return;
      setTaskSortMode(previous.sortMode);
      setTaskOrder(previous.order);
      message.error(t('plugins.tasks.sort.saveFailed', { error: formatPluginError(error) }));
    } finally {
      taskSortSavingRef.current = false;
    }
  };

  const handleTemplateScriptDragEnd = async (event: DragEndEvent) => {
    const { active: dragged, over } = event;
    if (!over || dragged.id === over.id || taskTemplateSortSavingRef.current) return;
    const fullOrderedIds = collectTemplateScriptItems(
      manifestTemplates,
      scripts,
      taskTemplateSortMode,
      taskTemplateOrder,
    ).map((item) => item.key);
    const nextOrder = reorderIdsByDrag(fullOrderedIds, String(dragged.id), String(over.id));
    if (!nextOrder) return;
    const previous = { sortMode: taskTemplateSortMode, order: taskTemplateOrder };
    const seq = taskTemplateSortRequestSeqRef.current + 1;
    taskTemplateSortRequestSeqRef.current = seq;
    taskTemplateSortSavingRef.current = true;
    setTaskTemplateSortMode('custom');
    setTaskTemplateOrder(nextOrder);
    try {
      const saved = await setPluginTaskTemplateSort({ sortMode: 'custom', order: nextOrder });
      if (seq !== taskTemplateSortRequestSeqRef.current) return;
      applyTaskTemplateSortState(saved);
    } catch (error) {
      if (seq !== taskTemplateSortRequestSeqRef.current) return;
      setTaskTemplateSortMode(previous.sortMode);
      setTaskTemplateOrder(previous.order);
      message.error(t('plugins.tasks.sort.reorderFailed', { error: formatPluginError(error) }));
    } finally {
      taskTemplateSortSavingRef.current = false;
    }
  };

  const handleResetTaskTemplateSort = async () => {
    if (taskTemplateSortSavingRef.current) return;
    const previous = { sortMode: taskTemplateSortMode, order: taskTemplateOrder };
    const seq = taskTemplateSortRequestSeqRef.current + 1;
    taskTemplateSortRequestSeqRef.current = seq;
    taskTemplateSortSavingRef.current = true;
    setTaskTemplateSortMode('default');
    setTaskTemplateOrder([]);
    try {
      const saved = await setPluginTaskTemplateSort({ sortMode: 'default', order: [] });
      if (seq !== taskTemplateSortRequestSeqRef.current) return;
      applyTaskTemplateSortState(saved);
      setScriptsReorderMode(false);
    } catch (error) {
      if (seq !== taskTemplateSortRequestSeqRef.current) return;
      setTaskTemplateSortMode(previous.sortMode);
      setTaskTemplateOrder(previous.order);
      message.error(t('plugins.tasks.sort.saveFailed', { error: formatPluginError(error) }));
    } finally {
      taskTemplateSortSavingRef.current = false;
    }
  };

  const handleResetCurrentSort = () => {
    if (subview === 'instances') void handleResetTaskSort();
    else void handleResetTaskTemplateSort();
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
    const entries = selectTaskRowStatusChips(
      resolution.statusFields,
      task.statusSummary,
      task.lastError || task.lastMessage,
      3,
    );
    if (entries.length === 0) return null;
    return (
      <div className={styles.statusChipRow}>
        {entries.map((entry) => (
          <span className={styles.statusChip} key={entry.key} title={`${entry.label}: ${entry.value}`}>
            <span className={styles.statusChipLabel}>{entry.label}</span>
            <span className={styles.statusChipValue}>{entry.value}</span>
          </span>
        ))}
      </div>
    );
  };

  const taskMenuItems = (task: PluginTaskView): MenuProps['items'] => {
    const deletable = canDeletePluginTask(task, tasks);
    const supportsBrowser = taskSupportsBrowserCapture(task, scripts, installedPlugins);
    const supportsDesktopBrowser = desktopRuntime && supportsBrowser;
    const items: NonNullable<MenuProps['items']> = [];
    if (supportsBrowser) {
      items.push({
        key: 'browser-login',
        icon: <Globe size={13} aria-hidden="true" />,
        label: desktopRuntime
          ? t('plugins.tasks.actions.browserLogin')
          : t('plugins.tasks.actions.webManualCheckin'),
        onClick: desktopRuntime
          ? () => void handleOpenBrowser(task)
          : () => handleOpenWebBrowser(task),
      });
    }
    if (taskHasAction(task, 'check_status', scripts, installedPlugins)) {
      items.push({
        key: 'check-status',
        icon: <RefreshCw size={13} aria-hidden="true" />,
        label: t('plugins.tasks.actions.checkStatus'),
        onClick: () => void handleCheckStatus(task),
      });
    }
    if (supportsDesktopBrowser) {
      items.push({
        key: 'clear-browser',
        icon: <Eraser size={13} aria-hidden="true" />,
        label: t('plugins.tasks.actions.clearBrowser'),
        onClick: () => handleClearBrowser(task),
      });
    }
    if (items.length > 0) items.push({ type: 'divider' });
    items.push({
      key: 'duplicate',
      icon: <Copy size={13} aria-hidden="true" />,
      label: t('plugins.tasks.actions.duplicate'),
      onClick: () => void handleDuplicateTask(task),
    });
    items.push({ type: 'divider' });
    items.push({
      key: 'delete',
      icon: <Trash2 size={13} aria-hidden="true" />,
      label: t('plugins.tasks.actions.deleteTask'),
      danger: deletable,
      disabled: !deletable,
      onClick: deletable ? () => handleDeleteTask(task) : undefined,
    });
    return items;
  };

  const taskProxyBadgeLabels = React.useMemo(() => ({
    direct: t('plugins.channelProxy.modeDirect'),
    system: t('plugins.channelProxy.modeSystem'),
    profile: (name: string) => t('plugins.tasks.table.proxyProfile', { name }),
    missingProfile: t('plugins.tasks.table.proxyMissing'),
  }), [t]);

  const renderTaskRow = (task: PluginTaskView, sortableRowId: string | null = null) => {
    const running = task.lastStatus === 'running';
    const busy = busyTaskIds.has(task.id);
    const supportsBrowser = taskSupportsBrowserCapture(task, scripts, installedPlugins);
    const lastMessage = task.lastError || task.lastMessage;
    const proxyBadge = formatTaskProxyBadge(
      task.proxySelection,
      proxyProfiles,
      taskProxyBadgeLabels,
      {
        profilesUnavailable: proxyProfilesLoading || proxyProfilesLoadFailed,
        profilesLoading: proxyProfilesLoading,
      },
    );
    const nextRun = task.nextRunAt
      ? t('plugins.tasks.table.nextRun', {
        time: formatTaskTimestamp(task.nextRunAt, i18n.language),
      })
      : t('plugins.tasks.table.noNextRun');
    const cells = (dragHandle: React.ReactNode) => (
      <>
        {dragHandle}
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
            {proxyBadge ? (
              <span
                className={`${styles.proxyPill}${proxyBadge.warning ? ` ${styles.proxyPillWarning}` : ''}`}
                title={proxyBadge.label}
              >
                {proxyBadge.warning ? <TriangleAlert size={11} aria-hidden="true" /> : null}
                <span className={styles.proxyPillText}>{proxyBadge.label}</span>
              </span>
            ) : null}
          </div>
          <div className={styles.taskMeta} title={taskTargetName(task)}>
            {taskTargetName(task)}
          </div>
          {renderStatusChips(task)}
        </div>
        <div className={styles.scheduleCell}>
          <span className={styles.cellPrimary}>
            {formatTaskScheduleSummary(task.schedule, t, task.jitterMinutes)}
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
          {supportsBrowser ? (
            <Tooltip
              title={desktopRuntime
                ? t('plugins.tasks.actions.browserLogin')
                : t('plugins.tasks.actions.webManualCheckin')}
            >
              <button
                type="button"
                className={styles.rowIconButton}
                aria-label={desktopRuntime
                  ? t('plugins.tasks.actions.browserLogin')
                  : t('plugins.tasks.actions.webManualCheckin')}
                onClick={desktopRuntime
                  ? () => void handleOpenBrowser(task)
                  : () => handleOpenWebBrowser(task)}
              >
                <Globe size={14} aria-hidden="true" />
              </button>
            </Tooltip>
          ) : null}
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
      </>
    );
    if (sortableRowId) {
      return (
        <SortableTaskRow
          key={sortableRowId}
          rowId={sortableRowId}
          draggable
          dragHandleLabel={t('plugins.tasks.sort.dragHandleLabel')}
          rowClassName={styles.taskTableRow}
          rowStyle={instancesGridStyle}
        >
          {(dragHandle) => cells(dragHandle)}
        </SortableTaskRow>
      );
    }
    return (
      <div className={styles.taskTableRow} style={instancesGridStyle} key={task.id}>
        {cells(null)}
      </div>
    );
  };

  const renderTemplateRow = (template: ManifestTaskTemplate, sortableRowId: string | null = null) => {
    const { plugin, manifestTask } = template;
    const instances = manifestInstanceCountByKey.get(template.key) ?? 0;
    const iconUrl = resolveTemplateIconUrl(plugin.icon);
    const pluginName = plugin.displayName || plugin.packageName || plugin.id;
    const description = (manifestTask.description ?? '').trim();
    const metaText = description ? `${pluginName} · ${description}` : pluginName;
    const cells = (dragHandle: React.ReactNode) => (
      <>
        {dragHandle}
        <div className={styles.scriptMainCell}>
          <div className={styles.scriptTitleRow}>
            <span className={styles.templateIcon} aria-hidden="true">
              {iconUrl ? (
                <img className={styles.templateIconImage} src={iconUrl} alt="" />
              ) : (
                <Clock size={12} aria-hidden="true" />
              )}
            </span>
            <span className={styles.scriptName} title={template.title}>{template.title}</span>
            <span className={`${styles.sourcePill} ${styles.sourcePillManifest}`}>
              {taskSourceLabel('manifest', t)}
            </span>
            <span className={styles.runnerPill}>{taskRunnerLabel(manifestTask.runner, t)}</span>
          </div>
          <div className={styles.taskMeta} title={metaText}>{metaText}</div>
        </div>
        <div className={styles.scheduleCell}>
          <span className={styles.cellPrimary}>
            {formatTaskScheduleSummary(manifestTask.defaultSchedule, t)}
          </span>
        </div>
        <div className={styles.instanceCell}>
          {instances > 0 ? (
            <Tooltip title={t('plugins.tasks.scripts.viewInstances')}>
              <button
                type="button"
                className={styles.instanceButton}
                aria-label={t('plugins.tasks.scripts.viewInstances')}
                onClick={() => handleViewTemplateInstances(template)}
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
        <div className={`${styles.actionsCell} ${styles.templateActionsCell}${sortableRowId ? ` ${styles.templateActionsCellSortable}` : ''}`}>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.compactActionButton}`}
            onClick={() => setConfigTarget({
              kind: 'new-manifest',
              plugin,
              manifestTask,
            })}
          >
            <Plus size={13} aria-hidden="true" />
            <span>{t('plugins.tasks.actions.createTask')}</span>
          </button>
        </div>
      </>
    );
    if (sortableRowId) {
      return (
        <SortableTaskRow
          key={sortableRowId}
          rowId={manifestTaskItemKey(plugin.id, manifestTask.id)}
          draggable
          dragHandleLabel={t('plugins.tasks.sort.dragHandleLabel')}
          rowClassName={styles.scriptTableRow}
          rowStyle={scriptsGridStyle}
        >
          {(dragHandle) => cells(dragHandle)}
        </SortableTaskRow>
      );
    }
    return (
      <div className={styles.scriptTableRow} style={scriptsGridStyle} key={`manifest:${template.key}`}>
        {cells(null)}
      </div>
    );
  };

  const renderScriptRow = (script: PluginTaskScript, sortableRowId: string | null = null) => {
    const busy = busyScriptIds.has(script.id);
    const domains = script.domains ?? [];
    const instances = instanceCountByScript.get(script.id) ?? 0;
    const cells = (dragHandle: React.ReactNode) => (
      <>
        {dragHandle}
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
      </>
    );
    if (sortableRowId) {
      return (
        <SortableTaskRow
          key={sortableRowId}
          rowId={scriptTaskItemKey(script.id)}
          draggable
          dragHandleLabel={t('plugins.tasks.sort.dragHandleLabel')}
          rowClassName={styles.scriptTableRow}
          rowStyle={scriptsGridStyle}
        >
          {(dragHandle) => cells(dragHandle)}
        </SortableTaskRow>
      );
    }
    return (
      <div className={styles.scriptTableRow} style={scriptsGridStyle} key={script.id}>
        {cells(null)}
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
    const hasMenuItems = manifestTemplates.length > 0 || enabledScripts.length > 0;
    const button = (
      <button
        type="button"
        className={className}
        onClick={hasMenuItems ? undefined : handleEmptyNewTask}
      >
        <Plus size={14} aria-hidden="true" />
        <span>{label}</span>
      </button>
    );
    if (!hasMenuItems) return button;

    const renderGroupHeader = (groupLabel: string, count: number) => (
      <span className={styles.newTaskGroupHeader}>
        <span>{groupLabel}</span>
        <span className={styles.newTaskGroupCount}>{count}</span>
      </span>
    );

    const items: NonNullable<MenuProps['items']> = [];
    if (manifestTemplates.length > 0) {
      items.push({
        type: 'group',
        key: 'manifest-templates',
        label: renderGroupHeader(
          t('plugins.tasks.actions.manifestTemplates'),
          manifestTemplates.length,
        ),
        children: manifestTemplates.map((template) => {
          const iconUrl = resolveTemplateIconUrl(template.plugin.icon);
          return {
            key: `manifest:${template.key}`,
            label: (
              <span className={styles.newTaskMenuItem}>
                <span className={styles.newTaskMenuIcon} aria-hidden="true">
                  {iconUrl ? (
                    <img className={styles.newTaskMenuIconImage} src={iconUrl} alt="" />
                  ) : (
                    <Clock size={14} aria-hidden="true" />
                  )}
                </span>
                <span className={styles.newTaskMenuLabel} title={template.title}>
                  {template.title}
                </span>
              </span>
            ),
            onClick: () => setConfigTarget({
              kind: 'new-manifest',
              plugin: template.plugin,
              manifestTask: template.manifestTask,
            }),
          };
        }),
      });
    }
    if (manifestTemplates.length > 0 && enabledScripts.length > 0) {
      items.push({ type: 'divider' });
    }
    if (enabledScripts.length > 0) {
      items.push({
        type: 'group',
        key: 'task-scripts',
        label: renderGroupHeader(
          t('plugins.tasks.actions.taskScripts'),
          enabledScripts.length,
        ),
        children: enabledScripts.map((script) => ({
          key: `script:${script.id}`,
          label: (
            <span className={styles.newTaskMenuItem}>
              <span
                className={`${styles.newTaskMenuIcon} ${styles.newTaskMenuIconScript}`}
                aria-hidden="true"
              >
                <FileCode2 size={14} aria-hidden="true" />
              </span>
              <span className={styles.newTaskMenuLabel} title={script.name}>
                {script.name}
              </span>
            </span>
          ),
          onClick: () => openNewTask(script),
        })),
      });
    }
    items.push({ type: 'divider' });
    items.push({
      key: 'write-new-script',
      icon: <Plus size={14} aria-hidden="true" />,
      label: t('plugins.tasks.actions.writeNewScript'),
      onClick: handleWriteScript,
    });

    return (
      <Dropdown
        trigger={['click']}
        rootClassName={styles.newTaskDropdown}
        menu={{ items }}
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
            onClick={() => setCfSolveOpen(true)}
          >
            <ShieldCheck size={14} aria-hidden="true" />
            <span>{t('plugins.tasks.actions.cfSolve')}</span>
          </button>
          <button
            type="button"
            className={styles.actionButton}
            onClick={() => setNotifyOpen(true)}
          >
            <Bell size={14} aria-hidden="true" />
            <span>{t('plugins.tasks.actions.notify')}</span>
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
              count: manifestTemplates.length + scripts.length,
            },
          ]}
          onChange={(nextSubview) => {
            setSubview(nextSubview);
            setQuery('');
            setSourceFilter('all');
            setStatusFilter('all');
            setInstancesReorderMode(false);
            setScriptsReorderMode(false);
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
        <Tooltip title={canReorder ? undefined : t('plugins.tasks.sort.disabledHint')}>
          <span className={styles.sortButtonWrap}>
            <button
              type="button"
              className={`${styles.actionButton}${reorderMode ? ` ${styles.actionButtonActive}` : ''}`}
              aria-pressed={reorderMode}
              disabled={!canReorder}
              onClick={toggleReorderMode}
            >
              {reorderMode
                ? <Check size={14} aria-hidden="true" />
                : <GripVertical size={14} aria-hidden="true" />}
              <span>{reorderMode ? t('plugins.tasks.sort.done') : t('plugins.tasks.sort.action')}</span>
            </button>
          </span>
        </Tooltip>
        <span className={styles.summaryText}>
          {subview === 'instances'
            ? t('plugins.tasks.summary.instances', {
              shown: filteredTasks.length,
              total: tasks.length,
            })
            : t('plugins.tasks.summary.scripts', {
              shown: filteredManifestTemplates.length + filteredScripts.length,
              total: manifestTemplates.length + scripts.length,
            })}
        </span>
      </div>

      {showReorderControls ? (
        <div
          className={styles.reorderBar}
          role="region"
          aria-label={t('plugins.tasks.sort.action')}
        >
          <span className={styles.reorderBarHint}>
            <GripVertical size={14} aria-hidden="true" />
            <span>{t('plugins.tasks.sort.reorderBarHint')}</span>
          </span>
          <div className={styles.reorderBarActions}>
            {currentSortMode === 'custom' ? (
              <button
                type="button"
                className={styles.textButton}
                onClick={handleResetCurrentSort}
              >
                {t('plugins.tasks.sort.resetDefault')}
              </button>
            ) : null}
            <button
              type="button"
              className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
              onClick={exitReorderMode}
            >
              <Check size={14} aria-hidden="true" />
              <span>{t('plugins.tasks.sort.done')}</span>
            </button>
          </div>
        </div>
      ) : null}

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
            <div className={styles.taskTableHeader} style={instancesGridStyle}>
              {showReorderControls ? <span aria-hidden="true" /> : null}
              <ResizableGridHeaderCell
                onResizeStart={(event) => startTaskInstanceResize('task', event)}
                onReset={() => resetTaskInstanceColumnWidth('task')}
                active={resizingTaskInstanceColumn === 'task'}
                gap={10}
              >
                {t('plugins.tasks.table.task')}
              </ResizableGridHeaderCell>
              <ResizableGridHeaderCell
                onResizeStart={(event) => startTaskInstanceResize('schedule', event)}
                onReset={() => resetTaskInstanceColumnWidth('schedule')}
                active={resizingTaskInstanceColumn === 'schedule'}
                gap={10}
              >
                {t('plugins.tasks.table.schedule')}
              </ResizableGridHeaderCell>
              <ResizableGridHeaderCell
                onResizeStart={(event) => startTaskInstanceResize('lastRun', event)}
                onReset={() => resetTaskInstanceColumnWidth('lastRun')}
                active={resizingTaskInstanceColumn === 'lastRun'}
                gap={10}
              >
                {t('plugins.tasks.table.lastRun')}
              </ResizableGridHeaderCell>
              <ResizableGridHeaderCell
                onResizeStart={(event) => startTaskInstanceResize('enabled', event)}
                onReset={() => resetTaskInstanceColumnWidth('enabled')}
                active={resizingTaskInstanceColumn === 'enabled'}
                gap={10}
              >
                {t('plugins.tasks.table.enabled')}
              </ResizableGridHeaderCell>
              <ResizableGridHeaderCell
                onResizeStart={(event) => startTaskInstanceResize('actions', event)}
                onReset={() => resetTaskInstanceColumnWidth('actions')}
                active={resizingTaskInstanceColumn === 'actions'}
                placement="edge"
                align="right"
              >
                {t('plugins.tasks.table.actions')}
              </ResizableGridHeaderCell>
            </div>
            {filteredTasks.length === 0 ? (
              <div className={styles.inlineEmpty}>{t('plugins.tasks.empty.filteredTasks')}</div>
            ) : showReorderControls ? (
              <DndContext
                sensors={taskSensors}
                collisionDetection={closestCenter}
                modifiers={[restrictToVerticalAxis]}
                onDragEnd={(event) => void handleTaskDragEnd(event)}
              >
                <SortableContext
                  items={orderedFilteredTasks.map((task) => task.id)}
                  strategy={verticalListSortingStrategy}
                >
                  {orderedFilteredTasks.map((task) => renderTaskRow(task, task.id))}
                </SortableContext>
              </DndContext>
            ) : (
              orderedFilteredTasks.map((task) => renderTaskRow(task))
            )}
          </div>
        )
      ) : manifestTemplates.length === 0 && scripts.length === 0 ? (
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
          <div className={styles.scriptTableHeader} style={scriptsGridStyle}>
            {showReorderControls ? <span aria-hidden="true" /> : null}
            <ResizableGridHeaderCell
              onResizeStart={(event) => startTaskScriptResize('script', event)}
              onReset={() => resetTaskScriptColumnWidth('script')}
              active={resizingTaskScriptColumn === 'script'}
              gap={10}
            >
              {t('plugins.tasks.table.script')}
            </ResizableGridHeaderCell>
            <ResizableGridHeaderCell
              onResizeStart={(event) => startTaskScriptResize('defaultSchedule', event)}
              onReset={() => resetTaskScriptColumnWidth('defaultSchedule')}
              active={resizingTaskScriptColumn === 'defaultSchedule'}
              gap={10}
            >
              {t('plugins.tasks.table.defaultSchedule')}
            </ResizableGridHeaderCell>
            <ResizableGridHeaderCell
              onResizeStart={(event) => startTaskScriptResize('instances', event)}
              onReset={() => resetTaskScriptColumnWidth('instances')}
              active={resizingTaskScriptColumn === 'instances'}
              gap={10}
            >
              {t('plugins.tasks.table.instances')}
            </ResizableGridHeaderCell>
            <ResizableGridHeaderCell
              onResizeStart={(event) => startTaskScriptResize('enabled', event)}
              onReset={() => resetTaskScriptColumnWidth('enabled')}
              active={resizingTaskScriptColumn === 'enabled'}
              gap={10}
            >
              {t('plugins.tasks.table.enabled')}
            </ResizableGridHeaderCell>
            <ResizableGridHeaderCell
              onResizeStart={(event) => startTaskScriptResize('notify', event)}
              onReset={() => resetTaskScriptColumnWidth('notify')}
              active={resizingTaskScriptColumn === 'notify'}
              gap={10}
            >
              {t('plugins.tasks.table.notify')}
            </ResizableGridHeaderCell>
            <ResizableGridHeaderCell
              onResizeStart={(event) => startTaskScriptResize('actions', event)}
              onReset={() => resetTaskScriptColumnWidth('actions')}
              active={resizingTaskScriptColumn === 'actions'}
              placement="edge"
              align="right"
            >
              {t('plugins.tasks.table.actions')}
            </ResizableGridHeaderCell>
          </div>
          {filteredManifestTemplates.length === 0 && filteredScripts.length === 0 ? (
            <div className={styles.inlineEmpty}>{t('plugins.tasks.empty.filteredScripts')}</div>
          ) : showReorderControls ? (
            <DndContext
              sensors={taskSensors}
              collisionDetection={closestCenter}
              modifiers={[restrictToVerticalAxis]}
              onDragEnd={(event) => void handleTemplateScriptDragEnd(event)}
            >
              <SortableContext
                items={filteredTemplateScriptItems.map((item) => item.key)}
                strategy={verticalListSortingStrategy}
              >
                {filteredTemplateScriptItems.map((item) => (
                  item.kind === 'manifest'
                    ? renderTemplateRow(item.template, item.key)
                    : renderScriptRow(item.script, item.key)
                ))}
              </SortableContext>
            </DndContext>
          ) : (
            filteredTemplateScriptItems.map((item) => (
              item.kind === 'manifest'
                ? renderTemplateRow(item.template)
                : renderScriptRow(item.script)
            ))
          )}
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
      <TaskBrowserSessionModal
        open={Boolean(browserModal)}
        taskId={browserModal?.taskId ?? null}
        taskName={browserModal?.taskName}
        webMode={Boolean(browserModal?.webMode)}
        siteUrl={browserModal?.siteUrl ?? null}
        refreshActionId={browserModal?.refreshActionId ?? null}
        onClose={() => setBrowserModal(null)}
        onCaptured={(result) => {
          setTasks((current) => current.map((item) => (
            item.id === result.task.id ? result.task : item
          )));
          if (browserModal?.webMode) {
            if (result.outcome.success) {
              message.success(
                result.outcome.message || t('plugins.tasks.toast.checkStatusSuccess'),
              );
            }
            void loadAll(true);
          }
        }}
      />
      <TaskRunsDrawer
        open={Boolean(runsTask)}
        task={runsTask}
        onClose={() => setRunsTask(null)}
      />
      <TaskCfSolveModal
        open={cfSolveOpen}
        onClose={() => setCfSolveOpen(false)}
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
