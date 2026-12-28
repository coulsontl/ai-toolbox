import React from 'react';
import {
  App,
  AppButton,
  Input,
  InputNumber,
  Modal,
  Select,
  Spin,
  Switch,
  Tooltip,
} from '@/ui';
import {
  Bell,
  CalendarCheck,
  ChevronDown,
  ChevronRight,
  CircleAlert,
  Clock,
  Loader2,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  Save,
  Search,
  Trash2,
  X,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import {
  clearCheckinRuns,
  deleteCheckinPlan,
  getPluginTaskNotifySettings,
  listCheckinRuns,
  runCheckinPlanNow,
  saveCheckinRetryConfig,
  setCheckinEnabled,
  setCheckinPlanEnabled,
  type CheckinAccountSlotView,
  type CheckinPlan,
  type CheckinPlanOverview,
  type CheckinRetryConfig,
  type CheckinRunRecord,
  type CheckinRunsQuery,
  type CheckinScheduleSnapshot,
  type CheckinWindowGroupView,
  type PluginAccountSummary,
  type PluginProviderRow,
  type PluginTaskNotifySettings,
} from '@/services';
import PluginIcon from './PluginIcon';
import CheckinPlanEditorModal from './CheckinPlanEditorModal';
import TaskNotifyModal from './TaskNotifyModal';
import {
  CHECKIN_DESKTOP_NOTIFY_CHANNEL_ID,
  DEFAULT_MAX_RETRIES_PER_DAY,
  DEFAULT_RETRY_DELAY_MINUTES,
  MAX_FIXED_RETRY_TIMES,
  MAX_MAX_RETRIES_PER_DAY,
  MAX_RETRY_DELAY_MINUTES,
  MIN_MAX_RETRIES_PER_DAY,
  MIN_RETRY_DELAY_MINUTES,
  formatBeijingDateTime,
  formatBeijingShortTime,
  formatHhmm,
  normalizeCheckinNotifyChannelIds,
  normalizeCheckinNotifyMode,
  normalizeWindowLabel,
  parseHhmm,
  resolvePlanProviderWindow,
} from '../utils/checkinHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import styles from './CheckinOrchestrationModal.module.less';

type CheckinOrchestrationTab = 'plans' | 'retry' | 'runs';
type CheckinRunsRange = 'all' | 'today' | '7d' | '30d';

interface CheckinOrchestrationModalProps {
  open: boolean;
  onClose: () => void;
  snapshot: CheckinScheduleSnapshot | null;
  loading: boolean;
  loadError: string | null;
  onRefresh: () => Promise<void>;
  providers: readonly PluginProviderRow[];
  accounts: readonly PluginAccountSummary[];
}

const RUNS_LIMIT = 200;
const DEFAULT_FIXED_RETRY_TIMES = ['12:00', '20:00'];

const clampInt = (value: number, min: number, max: number): number =>
  Math.min(max, Math.max(min, Math.round(value)));

const cloneRetryConfig = (retry?: CheckinRetryConfig | null): CheckinRetryConfig => ({
  autoRetryEnabled: retry?.autoRetryEnabled ?? true,
  retryDelayMinutes: retry?.retryDelayMinutes ?? DEFAULT_RETRY_DELAY_MINUTES,
  maxRetriesPerDay: retry?.maxRetriesPerDay ?? DEFAULT_MAX_RETRIES_PER_DAY,
  fixedRetryEnabled: retry?.fixedRetryEnabled ?? false,
  fixedRetryTimes: [...(retry?.fixedRetryTimes ?? DEFAULT_FIXED_RETRY_TIMES)],
});

const normalizeFixedRetryTimes = (times: readonly string[]): string[] => {
  const unique = new Set<string>();
  for (const raw of times) {
    const parsed = parseHhmm(raw);
    if (parsed !== null) {
      unique.add(formatHhmm(parsed));
    }
  }
  return [...unique].sort().slice(0, MAX_FIXED_RETRY_TIMES);
};

const normalizeRetryConfig = (retry: CheckinRetryConfig): CheckinRetryConfig => ({
  autoRetryEnabled: retry.autoRetryEnabled,
  retryDelayMinutes: clampInt(
    retry.retryDelayMinutes,
    MIN_RETRY_DELAY_MINUTES,
    MAX_RETRY_DELAY_MINUTES,
  ),
  maxRetriesPerDay: clampInt(
    retry.maxRetriesPerDay,
    MIN_MAX_RETRIES_PER_DAY,
    MAX_MAX_RETRIES_PER_DAY,
  ),
  fixedRetryEnabled: retry.fixedRetryEnabled,
  fixedRetryTimes: normalizeFixedRetryTimes(retry.fixedRetryTimes),
});

const retryConfigSignature = (retry: CheckinRetryConfig): string =>
  JSON.stringify(normalizeRetryConfig(retry));

const formatCreditValue = (credit: number): string => {
  if (!Number.isFinite(credit)) {
    return String(credit);
  }
  return Number.isInteger(credit) ? String(credit) : String(Number(credit.toFixed(2)));
};

const CheckinOrchestrationModal: React.FC<CheckinOrchestrationModalProps> = ({
  open,
  onClose,
  snapshot,
  loading,
  loadError,
  onRefresh,
  providers,
  accounts,
}) => {
  const { t } = useTranslation();
  const { message, modal } = App.useApp();

  const [activeTab, setActiveTab] = React.useState<CheckinOrchestrationTab>('plans');
  const [refreshing, setRefreshing] = React.useState(false);
  const [globalBusy, setGlobalBusy] = React.useState(false);
  const [expandedPlanIds, setExpandedPlanIds] = React.useState<Set<string>>(
    () => new Set(),
  );
  const [planToggleBusyId, setPlanToggleBusyId] = React.useState<string | null>(null);
  const [runningPlanId, setRunningPlanId] = React.useState<string | null>(null);
  const [editorOpen, setEditorOpen] = React.useState(false);
  const [editingPlan, setEditingPlan] = React.useState<CheckinPlan | null>(null);
  const [notifySettings, setNotifySettings] = React.useState<PluginTaskNotifySettings | null>(
    null,
  );
  const [notifyModalOpen, setNotifyModalOpen] = React.useState(false);
  const notifySettingsRequestSeqRef = React.useRef(0);

  const [retryDraft, setRetryDraft] = React.useState<CheckinRetryConfig>(
    () => cloneRetryConfig(null),
  );
  const [retryBaseline, setRetryBaseline] = React.useState<CheckinRetryConfig>(
    () => cloneRetryConfig(null),
  );
  const [retrySaving, setRetrySaving] = React.useState(false);
  const [retryError, setRetryError] = React.useState<string | null>(null);
  const [retryTimeInput, setRetryTimeInput] = React.useState('');
  const [retryTimeError, setRetryTimeError] = React.useState<string | null>(null);
  const retryDirtyRef = React.useRef(false);

  const [rangeFilter, setRangeFilter] = React.useState<CheckinRunsRange>('all');
  const [providerFilter, setProviderFilter] = React.useState('');
  const [sourceFilter, setSourceFilter] = React.useState('');
  const [outcomeFilter, setOutcomeFilter] = React.useState('');
  const [searchInput, setSearchInput] = React.useState('');
  const [debouncedSearch, setDebouncedSearch] = React.useState('');
  const [runs, setRuns] = React.useState<CheckinRunRecord[]>([]);
  const [runsTotal, setRunsTotal] = React.useState(0);
  const [runsLoading, setRunsLoading] = React.useState(false);
  const [runsError, setRunsError] = React.useState<string | null>(null);
  const [runsRefreshNonce, setRunsRefreshNonce] = React.useState(0);
  const [clearingRuns, setClearingRuns] = React.useState(false);
  const runsRequestSeqRef = React.useRef(0);

  const retryDraftDirty = retryConfigSignature(retryDraft)
    !== retryConfigSignature(retryBaseline);
  retryDirtyRef.current = retryDraftDirty;
  const retrySignature = snapshot
    ? retryConfigSignature(snapshot.config.retry)
    : '';

  React.useEffect(() => {
    if (!open) {
      return;
    }
    setActiveTab('plans');
    setExpandedPlanIds(new Set());
    setRunningPlanId(null);
    setPlanToggleBusyId(null);
    setGlobalBusy(false);
    setRefreshing(false);
    setEditorOpen(false);
    setEditingPlan(null);
    setNotifyModalOpen(false);
    setNotifySettings(null);
    const serverRetry = cloneRetryConfig(snapshot?.config.retry);
    setRetryDraft(serverRetry);
    setRetryBaseline(serverRetry);
    setRetryTimeInput('');
    setRetryTimeError(null);
    setRetryError(null);
    setRetrySaving(false);
    setRangeFilter('all');
    setProviderFilter('');
    setSourceFilter('');
    setOutcomeFilter('');
    setSearchInput('');
    setDebouncedSearch('');
    setRuns([]);
    setRunsTotal(0);
    setRunsError(null);
    setRunsLoading(false);
    setClearingRuns(false);
    runsRequestSeqRef.current += 1;
  }, [open]);

  // Silently prime the shared notification settings so channel choices can
  // explain disabled / missing targets. Failure never blocks the workbench.
  React.useEffect(() => {
    if (!open) {
      notifySettingsRequestSeqRef.current += 1;
      return;
    }
    const seq = notifySettingsRequestSeqRef.current + 1;
    notifySettingsRequestSeqRef.current = seq;
    void getPluginTaskNotifySettings()
      .then((settings) => {
        if (seq === notifySettingsRequestSeqRef.current) {
          setNotifySettings(settings);
        }
      })
      .catch(() => {
        if (seq === notifySettingsRequestSeqRef.current) {
          setNotifySettings(null);
        }
      });
  }, [open]);

  // Follow server-side retry changes only while the form is clean.
  React.useEffect(() => {
    if (!open || !snapshot) {
      return;
    }
    if (retryDirtyRef.current) {
      return;
    }
    const serverRetry = cloneRetryConfig(snapshot.config.retry);
    setRetryDraft(serverRetry);
    setRetryBaseline(serverRetry);
  }, [open, retrySignature]);

  React.useEffect(() => {
    const timer = window.setTimeout(() => setDebouncedSearch(searchInput.trim()), 250);
    return () => window.clearTimeout(timer);
  }, [searchInput]);

  const checkinProviders = React.useMemo(
    () => providers.filter((provider) => provider.checkin),
    [providers],
  );
  const providerNameById = React.useMemo(() => {
    const map = new Map<string, string>();
    for (const provider of providers) {
      map.set(provider.id, provider.name?.trim() || provider.id);
    }
    return map;
  }, [providers]);
  const snapshotHasPlanChannels = snapshot?.plans.some(
    (overview) => overview.plan.providers.length > 0,
  ) ?? false;
  const hasAnyCheckinChannel = checkinProviders.length > 0 || snapshotHasPlanChannels;

  const notifyChannelKindLabel = React.useCallback((kind: string): string => {
    switch (kind) {
      case 'wecom':
        return t('plugins.tasks.notify.kindWecom');
      case 'dingtalk':
        return t('plugins.tasks.notify.kindDingtalk');
      case 'webhook':
        return t('plugins.tasks.notify.kindWebhook');
      case 'telegram':
        return t('plugins.tasks.notify.kindTelegram');
      case 'bark':
        return t('plugins.tasks.notify.kindBark');
      default:
        return kind;
    }
  }, [t]);

  const formatNotifyTargets = (rawChannelIds?: readonly string[] | null): string => {
    const channelIds = normalizeCheckinNotifyChannelIds(rawChannelIds);
    if (channelIds.length === 0) {
      return t('plugins.checkin.notify.allEnabledTargets');
    }
    const channelById = new Map(
      (notifySettings?.channels ?? []).map((channel) => [channel.id, channel]),
    );
    const labels = channelIds.map((id) => {
      if (id === CHECKIN_DESKTOP_NOTIFY_CHANNEL_ID) {
        const desktopLabel = t('plugins.checkin.notify.desktopOption');
        return notifySettings && !notifySettings.desktop.enabled
          ? `${desktopLabel}${t('plugins.checkin.notify.disabledSuffix')}`
          : desktopLabel;
      }
      const channel = channelById.get(id);
      if (!channel) {
        return notifySettings
          ? t('plugins.checkin.notify.deletedOption', { id })
          : id;
      }
      const kindLabel = notifyChannelKindLabel(channel.kind);
      const name = channel.name.trim() || kindLabel;
      return channel.enabled
        ? name
        : `${name}${t('plugins.checkin.notify.disabledSuffix')}`;
    });
    return labels.join(t('plugins.checkin.listSeparator'));
  };

  const globalEnabled = Boolean(snapshot?.config.enabled);
  const nextRunShort = formatBeijingShortTime(snapshot?.nextRunAt);
  let scheduleStatusText = t('plugins.checkin.schedulePaused');
  if (globalEnabled) {
    scheduleStatusText = nextRunShort
      ? t('plugins.checkin.scheduleEnabled', { time: nextRunShort })
      : t('plugins.checkin.scheduleEnabledNoNext');
  }
  const statusDotClass = !globalEnabled
    ? styles.statusDotOff
    : nextRunShort
      ? styles.statusDotOn
      : styles.statusDotIdle;

  const fetchRuns = React.useCallback(async () => {
    const seq = runsRequestSeqRef.current + 1;
    runsRequestSeqRef.current = seq;
    setRunsLoading(true);
    try {
      const response = await listCheckinRuns({
        range: rangeFilter,
        providerId: providerFilter || null,
        source: (sourceFilter || null) as CheckinRunsQuery['source'],
        outcome: outcomeFilter || null,
        search: debouncedSearch || null,
        limit: RUNS_LIMIT,
      });
      if (seq !== runsRequestSeqRef.current) {
        return;
      }
      setRuns(response.items);
      setRunsTotal(response.total);
      setRunsError(null);
    } catch (error) {
      if (seq !== runsRequestSeqRef.current) {
        return;
      }
      setRunsError(formatPluginError(error));
    } finally {
      if (seq === runsRequestSeqRef.current) {
        setRunsLoading(false);
      }
    }
  }, [debouncedSearch, outcomeFilter, providerFilter, rangeFilter, sourceFilter]);

  React.useEffect(() => {
    if (!open || activeTab !== 'runs') {
      return;
    }
    void fetchRuns();
  }, [
    activeTab,
    fetchRuns,
    open,
    runsRefreshNonce,
    snapshot?.serverTime,
  ]);

  const runsProviderOptions = React.useMemo(() => {
    const map = new Map<string, string>();
    for (const provider of checkinProviders) {
      map.set(provider.id, provider.name?.trim() || provider.id);
    }
    for (const overview of snapshot?.plans ?? []) {
      for (const provider of overview.plan.providers) {
        const providerId = provider.providerId.trim();
        if (providerId && !map.has(providerId)) {
          map.set(providerId, providerNameById.get(providerId) || providerId);
        }
      }
    }
    for (const run of runs) {
      if (run.providerId && !map.has(run.providerId)) {
        map.set(
          run.providerId,
          providerNameById.get(run.providerId) || run.providerName?.trim() || run.providerId,
        );
      }
    }
    return [...map.entries()]
      .map(([value, label]) => ({ value, label }))
      .sort((left, right) => left.label.localeCompare(right.label));
  }, [checkinProviders, providerNameById, runs, snapshot]);

  const handleManualRefresh = async () => {
    setRefreshing(true);
    try {
      await onRefresh();
    } finally {
      setRefreshing(false);
    }
  };

  const handleToggleGlobal = async (enabled: boolean) => {
    if (!snapshot) {
      return;
    }
    setGlobalBusy(true);
    try {
      await setCheckinEnabled(enabled);
      await onRefresh();
      message.success(
        enabled
          ? t('plugins.checkin.enabledToastOn')
          : t('plugins.checkin.enabledToastOff'),
      );
    } catch (error) {
      message.error(
        t('plugins.checkin.toggleEnabledFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setGlobalBusy(false);
    }
  };

  const handleTogglePlan = async (plan: CheckinPlan, enabled: boolean) => {
    setPlanToggleBusyId(plan.id);
    try {
      await setCheckinPlanEnabled(plan.id, enabled);
      await onRefresh();
    } catch (error) {
      message.error(
        t('plugins.checkin.plans.toggleFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setPlanToggleBusyId(null);
    }
  };

  const handleRunPlan = async (planOverview: CheckinPlanOverview) => {
    const plan = planOverview.plan;
    setRunningPlanId(plan.id);
    try {
      const result = await runCheckinPlanNow(plan.id);
      if (result.total === 0) {
        message.info(t('plugins.checkin.plans.runNoAccounts'));
      } else {
        const summary = t('plugins.checkin.plans.runSuccess', {
          total: result.total,
          succeeded: result.succeeded,
          failed: result.failed,
          skipped: result.skipped,
        });
        if (result.failed > 0) {
          message.warning(summary);
        } else {
          message.success(summary);
        }
      }
      await onRefresh();
      setRunsRefreshNonce((current) => current + 1);
    } catch (error) {
      message.error(
        t('plugins.checkin.plans.runFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setRunningPlanId(null);
    }
  };

  const handleDeletePlan = (plan: CheckinPlan) => {
    const planDisplayName = plan.name.trim() || t('plugins.checkin.defaultPlanName');
    modal.confirm({
      title: t('plugins.checkin.plans.deleteConfirmTitle'),
      content: t('plugins.checkin.plans.deleteConfirmContent', { name: planDisplayName }),
      okText: t('plugins.checkin.plans.delete'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          await deleteCheckinPlan(plan.id);
          message.success(t('plugins.checkin.plans.deleteSuccess'));
          await onRefresh();
        } catch (error) {
          message.error(
            t('plugins.checkin.plans.deleteFailed', { error: formatPluginError(error) }),
          );
        }
      },
    });
  };

  const togglePlanExpanded = (planId: string) => {
    setExpandedPlanIds((current) => {
      const next = new Set(current);
      if (next.has(planId)) {
        next.delete(planId);
      } else {
        next.add(planId);
      }
      return next;
    });
  };

  const openCreateEditor = () => {
    setEditingPlan(null);
    setEditorOpen(true);
  };

  const openEditEditor = (plan: CheckinPlan) => {
    setEditingPlan(plan);
    setEditorOpen(true);
  };

  const handleEditorSaved = async () => {
    await onRefresh();
    setRunsRefreshNonce((current) => current + 1);
  };

  const updateRetryDraft = (updater: (current: CheckinRetryConfig) => CheckinRetryConfig) => {
    setRetryError(null);
    setRetryDraft(updater);
  };

  const handleRetryAdd = () => {
    if (retryDraft.fixedRetryTimes.length >= MAX_FIXED_RETRY_TIMES) {
      setRetryTimeError(t('plugins.checkin.retry.maxTimes'));
      return;
    }
    const raw = retryTimeInput.trim();
    const parsed = raw ? parseHhmm(raw) : null;
    if (parsed === null) {
      setRetryTimeError(t('plugins.checkin.retry.invalidTime'));
      return;
    }
    const formatted = formatHhmm(parsed);
    if (retryDraft.fixedRetryTimes.includes(formatted)) {
      setRetryTimeError(t('plugins.checkin.retry.duplicateTime'));
      return;
    }
    setRetryTimeError(null);
    updateRetryDraft((current) => ({
      ...current,
      fixedRetryTimes: normalizeFixedRetryTimes([...current.fixedRetryTimes, formatted]),
    }));
    setRetryTimeInput('');
  };

  const handleRetryRemove = (time: string) => {
    setRetryTimeError(null);
    updateRetryDraft((current) => ({
      ...current,
      fixedRetryTimes: current.fixedRetryTimes.filter((entry) => entry !== time),
    }));
  };

  const handleRetrySave = async () => {
    if (!retryDraftDirty || retrySaving) {
      return;
    }
    setRetrySaving(true);
    setRetryError(null);
    try {
      const saved = await saveCheckinRetryConfig(normalizeRetryConfig(retryDraft));
      const normalizedSaved = cloneRetryConfig(saved);
      setRetryDraft(normalizedSaved);
      setRetryBaseline(normalizedSaved);
      await onRefresh();
      message.success(t('plugins.checkin.retry.saveSuccess'));
    } catch (error) {
      setRetryError(
        t('plugins.checkin.retry.saveFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setRetrySaving(false);
    }
  };

  const handleClearRuns = () => {
    modal.confirm({
      title: t('plugins.checkin.runs.clearConfirmTitle'),
      content: t('plugins.checkin.runs.clearConfirmContent'),
      okText: t('plugins.checkin.runs.clear'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        setClearingRuns(true);
        try {
          const removed = await clearCheckinRuns();
          message.success(t('plugins.checkin.runs.clearSuccess', { count: removed }));
          setRuns([]);
          setRunsTotal(0);
          setRunsError(null);
          await onRefresh();
          setRunsRefreshNonce((current) => current + 1);
        } catch (error) {
          message.error(
            t('plugins.checkin.runs.clearFailed', { error: formatPluginError(error) }),
          );
        } finally {
          setClearingRuns(false);
        }
      },
    });
  };

  const slotStatusLabel = (status: string): string => {
    if (status === 'done') return t('plugins.checkin.slotStatus.done');
    if (status === 'settled') return t('plugins.checkin.slotStatus.settled');
    if (status === 'failed') return t('plugins.checkin.slotStatus.failed');
    if (status === 'waiting_until') return t('plugins.checkin.slotStatus.waitingUntil');
    if (status === 'pending') return t('plugins.checkin.slotStatus.pending');
    return status;
  };

  const slotStatusClass = (status: string): string => {
    if (status === 'done') return styles.slotBadgeDone;
    if (status === 'settled') return styles.slotBadgeNeutral;
    if (status === 'failed') return styles.slotBadgeFailed;
    if (status === 'waiting_until') return styles.slotBadgeWaiting;
    return styles.slotBadgeNeutral;
  };

  const outcomeLabel = (outcome: string | null | undefined): string => {
    if (outcome === 'claimed') return t('plugins.checkin.outcome.claimed');
    if (outcome === 'done') return t('plugins.checkin.outcome.done');
    if (outcome === 'ineligible') return t('plugins.checkin.outcome.ineligible');
    if (outcome === 'inactive') return t('plugins.checkin.outcome.inactive');
    if (outcome === 'captcha') return t('plugins.checkin.outcome.captcha');
    if (outcome === 'action_required') return t('plugins.checkin.outcome.actionRequired');
    if (outcome === 'failed') return t('plugins.checkin.outcome.failed');
    const trimmed = (outcome ?? '').trim();
    return trimmed || t('plugins.checkin.outcome.unknown');
  };

  const outcomeClass = (outcome: string | null | undefined): string => {
    if (outcome === 'claimed' || outcome === 'done') return styles.outcomeSuccess;
    if (outcome === 'captcha' || outcome === 'action_required') return styles.outcomeWarning;
    if (outcome === 'failed') return styles.outcomeError;
    return styles.outcomeNeutral;
  };

  const runSourceLabel = (record: CheckinRunRecord): string => {
    if (record.source === 'scheduled') {
      const windowText = normalizeWindowLabel(record.windowLabel);
      const label = t('plugins.checkin.runs.sourceScheduled');
      return windowText ? `${label} · ${windowText}` : label;
    }
    if (record.source === 'retry') {
      const windowText = normalizeWindowLabel(record.windowLabel);
      const label = t('plugins.checkin.runs.sourceRetry');
      return windowText ? `${label} · ${windowText}` : label;
    }
    if (record.source === 'manual') {
      return t('plugins.checkin.runs.sourceManual');
    }
    return record.source?.trim() || '—';
  };

  const runMessageText = (record: CheckinRunRecord): string => {
    const parts: string[] = [];
    if (typeof record.credit === 'number' && Number.isFinite(record.credit)) {
      parts.push(t('plugins.checkin.runs.credit', {
        credit: formatCreditValue(record.credit),
      }));
    }
    if (typeof record.streak === 'number' && Number.isFinite(record.streak)) {
      parts.push(t('plugins.checkin.runs.streak', { streak: record.streak }));
    }
    const detail = (record.message ?? '').trim();
    if (detail) {
      parts.push(detail);
    }
    return parts.join(' · ');
  };

  const renderWindowStatus = (group: CheckinWindowGroupView): string => {
    if (group.totalAccounts === 0) {
      return t('plugins.checkin.plans.windowEmpty');
    }
    if (group.failedAccounts > 0) {
      if (group.completedAccounts >= group.totalAccounts) {
        return t('plugins.checkin.plans.windowFailed', {
          completed: group.completedAccounts,
          total: group.totalAccounts,
          failed: group.failedAccounts,
        });
      }
      return t('plugins.checkin.plans.windowPendingFailed', {
        completed: group.completedAccounts,
        total: group.totalAccounts,
        failed: group.failedAccounts,
      });
    }
    if (group.completedAccounts >= group.totalAccounts) {
      return t('plugins.checkin.plans.windowCompleted', {
        completed: group.completedAccounts,
        total: group.totalAccounts,
      });
    }
    return t('plugins.checkin.plans.windowPending', {
      completed: group.completedAccounts,
      total: group.totalAccounts,
    });
  };

  const renderSlot = (slot: CheckinAccountSlotView) => {
    const displayName = slot.displayName?.trim() || slot.accountKey;
    const errorMessage = (slot.lastCheckinMessage ?? '').trim();
    const nextRetryText = slot.nextRetryAt
      ? t('plugins.checkin.plans.slotNextRetry', {
        time: formatBeijingShortTime(slot.nextRetryAt) || slot.nextRetryAt,
      })
      : '';
    const retryCountText = slot.retryCountToday > 0
      ? t('plugins.checkin.plans.slotRetryCount', { count: slot.retryCountToday })
      : '';
    const untilText = slot.status === 'waiting_until' && slot.lastCheckinUntil
      ? t('plugins.checkin.plans.slotUntil', {
        time: formatBeijingShortTime(slot.lastCheckinUntil) || slot.lastCheckinUntil,
      })
      : '';
    const showFailureDetails = slot.status === 'failed'
      && (nextRetryText || errorMessage || slot.retryCountToday > 0);

    return (
      <div key={slot.accountKey} className={styles.slotRow}>
        <div className={styles.slotMain}>
          <span className={styles.slotAccount} title={displayName}>{displayName}</span>
          <span className={styles.slotScheduled}>
            {t('plugins.checkin.plans.slotScheduled', { time: slot.scheduledTime })}
          </span>
          <span className={`${styles.slotBadge} ${slotStatusClass(slot.status)}`}>
            {slotStatusLabel(slot.status)}
          </span>
        </div>
        {untilText ? (
          <div className={styles.slotMeta}>{untilText}</div>
        ) : null}
        {showFailureDetails ? (
          <div className={styles.slotFailureMeta}>
            {nextRetryText ? <span>{nextRetryText}</span> : null}
            {retryCountText ? <span>{retryCountText}</span> : null}
            {errorMessage ? (
              <Tooltip title={errorMessage}>
                <span className={styles.slotError} tabIndex={0}>
                  <CircleAlert size={11} aria-hidden="true" />
                  <span>{errorMessage}</span>
                </span>
              </Tooltip>
            ) : null}
          </div>
        ) : null}
      </div>
    );
  };

  const renderPlanCard = (overview: CheckinPlanOverview) => {
    const plan = overview.plan;
    const expanded = expandedPlanIds.has(plan.id);
    const planWindow = resolvePlanProviderWindow(plan.startTime, plan.endTime);
    const planWindowLabel = `${planWindow.start}–${planWindow.end}`;
    const planTitle = plan.name.trim() || t('plugins.checkin.defaultPlanName');
    const lastRunText = formatBeijingShortTime(plan.lastRunAt);
    const running = runningPlanId === plan.id;
    const toggling = planToggleBusyId === plan.id;

    return (
      <article key={plan.id} className={styles.planCard}>
        <div className={styles.planHeader}>
          <div className={styles.planHeaderMain}>
            <Switch
              size="small"
              checked={plan.enabled}
              loading={toggling}
              disabled={toggling}
              aria-label={`${planTitle} ${t('plugins.accounts.autoCheckin')}`}
              onChange={(checked) => void handleTogglePlan(plan, checked)}
            />
            <div className={styles.planHeading}>
              <div className={styles.planTitleRow}>
                <span className={styles.planTitle} title={planTitle}>{planTitle}</span>
                <span className={styles.planWindowBadge}>{planWindowLabel}</span>
              </div>
              <div className={styles.planMeta}>
                <span>
                  {t('plugins.checkin.plans.channelCount', { count: plan.providers.length })}
                </span>
                <span aria-hidden="true">·</span>
                <span>
                  {t('plugins.checkin.plans.accountCount', { count: overview.totalAccounts })}
                </span>
                <span aria-hidden="true">·</span>
                <span>
                  {lastRunText
                    ? t('plugins.checkin.plans.lastRun', { time: lastRunText })
                    : t('plugins.checkin.plans.neverRun')}
                </span>
              </div>
            </div>
          </div>
          <div className={styles.planActions}>
            <button
              type="button"
              className={styles.planActionButton}
              aria-expanded={expanded}
              onClick={() => togglePlanExpanded(plan.id)}
            >
              {expanded
                ? <ChevronDown size={14} aria-hidden="true" />
                : <ChevronRight size={14} aria-hidden="true" />}
              <span>
                {expanded
                  ? t('plugins.checkin.plans.collapse')
                  : t('plugins.checkin.plans.expand')}
              </span>
            </button>
            <button
              type="button"
              className={styles.planActionButton}
              disabled={running}
              onClick={() => void handleRunPlan(overview)}
            >
              {running
                ? <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                : <Play size={14} aria-hidden="true" />}
              <span>{t('plugins.checkin.plans.runNow')}</span>
            </button>
            <button
              type="button"
              className={styles.planActionButton}
              disabled={running}
              onClick={() => openEditEditor(plan)}
            >
              <Pencil size={14} aria-hidden="true" />
              <span>{t('plugins.checkin.plans.edit')}</span>
            </button>
            <button
              type="button"
              className={`${styles.planActionButton} ${styles.planActionDanger}`}
              disabled={running}
              onClick={() => handleDeletePlan(plan)}
            >
              <Trash2 size={14} aria-hidden="true" />
              <span>{t('plugins.checkin.plans.delete')}</span>
            </button>
          </div>
        </div>

        {plan.providers.length === 0 ? (
          <div className={styles.planEmpty}>
            {t('plugins.checkin.plans.planEmpty')}
          </div>
        ) : overview.windows.length > 0 ? (
          <div className={styles.windowStrip}>
            {overview.windows.map((group) => {
              const names = group.providerIds.map(
                (providerId) => providerNameById.get(providerId) || providerId,
              );
              const separator = t('plugins.checkin.listSeparator');
              return (
                <div
                  key={`${group.windowStart}-${group.windowEnd}`}
                  className={styles.windowBlock}
                >
                  <div className={styles.windowBlockHead}>
                    <span className={styles.windowTime}>
                      {group.windowStart}–{group.windowEnd}
                    </span>
                    <span className={styles.windowStatus}>{renderWindowStatus(group)}</span>
                  </div>
                  <span className={styles.windowChannels} title={names.join(separator)}>
                    {names.join(separator)}
                  </span>
                </div>
              );
            })}
          </div>
        ) : (
          <div className={styles.planNoWindows}>
            {t('plugins.checkin.plans.noEnabledAccounts')}
          </div>
        )}

        {expanded ? (
          plan.providers.length === 0 ? null : (
            <div className={styles.channelGrid}>
              {plan.providers.map((planProvider) => {
                const providerId = planProvider.providerId.trim();
                const provider = providers.find((entry) => entry.id === providerId);
                const displayName = provider?.name?.trim() || providerId;
                const effectiveWindow = resolvePlanProviderWindow(
                  plan.startTime,
                  plan.endTime,
                  planProvider.customStartTime,
                );
                const slots = overview.slots.filter((slot) => slot.providerId === providerId);
                const completed = slots.filter(
                  (slot) => slot.status === 'done' || slot.status === 'settled',
                ).length;
                const failed = slots.filter((slot) => slot.status === 'failed').length;
                const total = slots.length;
                const providerNotifyMode = normalizeCheckinNotifyMode(
                  planProvider.notifyMode,
                );
                return (
                  <div key={providerId} className={styles.channelItem}>
                    <div className={styles.channelItemHead}>
                      <PluginIcon
                        icon={provider?.icon ?? ''}
                        name={displayName}
                        size={22}
                      />
                      <div className={styles.channelItemInfo}>
                        <span className={styles.channelItemName} title={displayName}>
                          {displayName}
                        </span>
                        <span className={styles.channelItemMeta}>
                          <span>{effectiveWindow.start}–{effectiveWindow.end}</span>
                          <span aria-hidden="true">·</span>
                          <span>
                            {total === 0
                              ? t('plugins.checkin.plans.channelNoAccounts')
                              : t('plugins.checkin.plans.channelProgress', {
                                completed,
                                total,
                              })}
                          </span>
                          {failed > 0 ? (
                            <>
                              <span aria-hidden="true">·</span>
                              <span className={styles.channelFailedText}>
                                {t('plugins.checkin.plans.channelFailed', { failed })}
                              </span>
                            </>
                          ) : null}
                          {providerNotifyMode !== 'off' ? (
                            <>
                              <span aria-hidden="true">·</span>
                              <Tooltip
                                title={t('plugins.checkin.notify.pushTargets', {
                                  targets: formatNotifyTargets(planProvider.notifyChannelIds),
                                })}
                              >
                                <span className={styles.notifyBadge} tabIndex={0}>
                                  <Bell size={11} aria-hidden="true" />
                                  <span>
                                    {providerNotifyMode === 'always'
                                      ? t('plugins.checkin.notify.badgeAlways')
                                      : t('plugins.checkin.notify.badgeOnFailure')}
                                  </span>
                                </span>
                              </Tooltip>
                            </>
                          ) : null}
                        </span>
                      </div>
                    </div>
                    {slots.length > 0 ? (
                      <div className={styles.slotList}>
                        {slots.map(renderSlot)}
                      </div>
                    ) : null}
                  </div>
                );
              })}
            </div>
          )
        ) : null}
      </article>
    );
  };

  const renderPlansTab = () => {
    if (!snapshot) {
      return null;
    }
    return (
      <div className={styles.tabPanel}>
        {!hasAnyCheckinChannel ? (
          <InlineNotice type="info" title={t('plugins.checkin.noCheckinProviders')} />
        ) : null}
        <div className={styles.plansToolbar}>
          <span className={styles.plansSummary}>
            {t('plugins.checkin.plans.summary', {
              plans: snapshot.plans.length,
              completed: snapshot.todayCompletedAccounts,
              total: snapshot.todayTotalAccounts,
            })}
          </span>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            onClick={openCreateEditor}
          >
            <Plus size={15} aria-hidden="true" />
            <span>{t('plugins.checkin.plans.new')}</span>
          </button>
        </div>
        {!hasAnyCheckinChannel || snapshot.plans.length === 0 ? (
          <div className={styles.emptyState}>
            <span className={styles.emptyIcon}>
              <CalendarCheck size={22} aria-hidden="true" />
            </span>
            <div className={styles.emptyTitle}>{t('plugins.checkin.plans.emptyTitle')}</div>
            <p className={styles.emptyDesc}>{t('plugins.checkin.plans.emptyDesc')}</p>
          </div>
        ) : (
          <div className={styles.planList}>
            {snapshot.plans.map(renderPlanCard)}
          </div>
        )}
      </div>
    );
  };

  const renderRetryTab = () => (
    <div className={styles.tabPanel}>
      <section className={styles.sectionCard}>
        <div className={styles.sectionHead}>
          <h3 className={styles.sectionTitle}>{t('plugins.checkin.retry.sectionRetry')}</h3>
          <p className={styles.sectionHint}>{t('plugins.checkin.retry.autoRetryHint')}</p>
        </div>
        <div className={styles.formFieldRow}>
          <span className={styles.formLabel}>
            {t('plugins.checkin.retry.autoRetryEnabled')}
          </span>
          <div className={styles.formControl}>
            <Switch
              checked={retryDraft.autoRetryEnabled}
              disabled={retrySaving}
              aria-label={t('plugins.checkin.retry.autoRetryEnabled')}
              onChange={(checked) =>
                updateRetryDraft((current) => ({ ...current, autoRetryEnabled: checked }))}
            />
          </div>
        </div>
        <div className={styles.formFieldRow}>
          <span className={styles.formLabel}>{t('plugins.checkin.retry.delay')}</span>
          <div className={styles.formControl}>
            <InputNumber
              className={styles.numberInput}
              min={MIN_RETRY_DELAY_MINUTES}
              max={MAX_RETRY_DELAY_MINUTES}
              precision={0}
              value={retryDraft.retryDelayMinutes}
              disabled={retrySaving || !retryDraft.autoRetryEnabled}
              aria-label={t('plugins.checkin.retry.delay')}
              onChange={(value) => {
                if (typeof value === 'number' && Number.isFinite(value)) {
                  updateRetryDraft((current) => ({
                    ...current,
                    retryDelayMinutes: clampInt(
                      value,
                      MIN_RETRY_DELAY_MINUTES,
                      MAX_RETRY_DELAY_MINUTES,
                    ),
                  }));
                }
              }}
            />
            <span className={styles.inlineHint}>{t('plugins.checkin.retry.delayExtra')}</span>
          </div>
        </div>
        <div className={styles.formFieldRow}>
          <span className={styles.formLabel}>{t('plugins.checkin.retry.maxRetries')}</span>
          <div className={styles.formControl}>
            <InputNumber
              className={styles.numberInput}
              min={MIN_MAX_RETRIES_PER_DAY}
              max={MAX_MAX_RETRIES_PER_DAY}
              precision={0}
              value={retryDraft.maxRetriesPerDay}
              disabled={retrySaving || !retryDraft.autoRetryEnabled}
              aria-label={t('plugins.checkin.retry.maxRetries')}
              onChange={(value) => {
                if (typeof value === 'number' && Number.isFinite(value)) {
                  updateRetryDraft((current) => ({
                    ...current,
                    maxRetriesPerDay: clampInt(
                      value,
                      MIN_MAX_RETRIES_PER_DAY,
                      MAX_MAX_RETRIES_PER_DAY,
                    ),
                  }));
                }
              }}
            />
            <span className={styles.inlineHint}>{t('plugins.checkin.retry.maxRetriesExtra')}</span>
          </div>
        </div>
      </section>

      <section className={styles.sectionCard}>
        <div className={styles.sectionHead}>
          <h3 className={styles.sectionTitle}>{t('plugins.checkin.retry.fixedSection')}</h3>
          <p className={styles.sectionHint}>{t('plugins.checkin.retry.fixedHint')}</p>
        </div>
        <div className={styles.formFieldRow}>
          <span className={styles.formLabel}>
            {t('plugins.checkin.retry.fixedEnabled')}
          </span>
          <div className={styles.formControl}>
            <Switch
              checked={retryDraft.fixedRetryEnabled}
              disabled={retrySaving}
              aria-label={t('plugins.checkin.retry.fixedEnabled')}
              onChange={(checked) =>
                updateRetryDraft((current) => ({ ...current, fixedRetryEnabled: checked }))}
            />
          </div>
        </div>
        <div className={`${styles.formFieldRow} ${styles.formFieldRowTop}`}>
          <span className={styles.formLabel}>{t('plugins.checkin.retry.fixedTimesLabel')}</span>
          <div className={styles.fixedTimesControl}>
            <div className={styles.fixedTimesEditor}>
              <Input
                className={styles.timeInput}
                value={retryTimeInput}
                maxLength={5}
                disabled={retrySaving}
                placeholder={t('plugins.checkin.retry.fixedTimesPlaceholder')}
                aria-label={t('plugins.checkin.retry.fixedTimesLabel')}
                status={retryTimeError ? 'error' : undefined}
                onChange={(event) => {
                  setRetryTimeInput(event.target.value);
                  setRetryTimeError(null);
                }}
                onPressEnter={handleRetryAdd}
              />
              <button
                type="button"
                className={styles.smallButton}
                disabled={
                  retrySaving
                  || retryDraft.fixedRetryTimes.length >= MAX_FIXED_RETRY_TIMES
                }
                onClick={handleRetryAdd}
              >
                <Plus size={13} aria-hidden="true" />
                <span>{t('plugins.checkin.retry.addTime')}</span>
              </button>
            </div>
            {retryTimeError ? (
              <span className={styles.fieldError} role="alert">{retryTimeError}</span>
            ) : null}
            <div className={styles.timeList}>
              <div className={styles.timeListHead}>
                <span>
                  {t('plugins.checkin.retry.timesCount', {
                    count: retryDraft.fixedRetryTimes.length,
                  })}
                </span>
              </div>
              {retryDraft.fixedRetryTimes.length > 0 ? (
                <div className={styles.timeListBody} role="list">
                  {retryDraft.fixedRetryTimes.map((time) => (
                    <div key={time} className={styles.timeListItem} role="listitem">
                      <Clock
                        size={13}
                        className={styles.timeListItemIcon}
                        aria-hidden="true"
                      />
                      <span className={styles.timeListItemValue}>{time}</span>
                      <button
                        type="button"
                        className={styles.timeListItemRemove}
                        disabled={retrySaving}
                        aria-label={t('plugins.checkin.retry.removeTime', { time })}
                        title={t('plugins.checkin.retry.removeTime', { time })}
                        onClick={() => handleRetryRemove(time)}
                      >
                        <X size={13} aria-hidden="true" />
                      </button>
                    </div>
                  ))}
                </div>
              ) : (
                <div className={styles.timeListEmpty}>
                  {t('plugins.checkin.retry.noTimes')}
                </div>
              )}
            </div>
          </div>
        </div>
      </section>

      <InlineNotice type="info" title={t('plugins.checkin.retry.notice')} />

      {retryError ? (
        <InlineNotice type="error" title={retryError} />
      ) : null}

      <div className={styles.retryFooter}>
        <button
          type="button"
          className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
          disabled={!retryDraftDirty || retrySaving}
          onClick={() => void handleRetrySave()}
        >
          {retrySaving
            ? <Loader2 size={14} className={styles.spin} aria-hidden="true" />
            : <Save size={14} aria-hidden="true" />}
          <span>{t('plugins.checkin.retry.save')}</span>
        </button>
      </div>
    </div>
  );

  const renderRunsTab = () => {
    const rangeOptions: Array<{ value: CheckinRunsRange; label: string }> = [
      { value: 'all', label: t('plugins.checkin.runs.range.all') },
      { value: 'today', label: t('plugins.checkin.runs.range.today') },
      { value: '7d', label: t('plugins.checkin.runs.range.7d') },
      { value: '30d', label: t('plugins.checkin.runs.range.30d') },
    ];
    const sourceOptions = [
      { value: 'scheduled', label: t('plugins.checkin.runs.sourceScheduled') },
      { value: 'retry', label: t('plugins.checkin.runs.sourceRetry') },
      { value: 'manual', label: t('plugins.checkin.runs.sourceManual') },
    ];
    const outcomeOptions = [
      { value: 'claimed', label: t('plugins.checkin.outcome.claimed') },
      { value: 'done', label: t('plugins.checkin.outcome.done') },
      { value: 'ineligible', label: t('plugins.checkin.outcome.ineligible') },
      { value: 'inactive', label: t('plugins.checkin.outcome.inactive') },
      { value: 'captcha', label: t('plugins.checkin.outcome.captcha') },
      { value: 'action_required', label: t('plugins.checkin.outcome.actionRequired') },
      { value: 'failed', label: t('plugins.checkin.outcome.failed') },
    ];
    const hasActiveFilters = rangeFilter !== 'all'
      || providerFilter !== ''
      || sourceFilter !== ''
      || outcomeFilter !== ''
      || searchInput.trim() !== '';

    return (
      <div className={styles.tabPanel}>
        <div className={styles.runsToolbar}>
          <div className={styles.runsFilters}>
            <SegmentedTabs<CheckinRunsRange>
              value={rangeFilter}
              ariaLabel={t('plugins.checkin.runs.columns.time')}
              options={rangeOptions}
              onChange={setRangeFilter}
            />
            <Select<string>
              className={styles.filterSelect}
              value={providerFilter || undefined}
              allowClear
              popupMatchSelectWidth={false}
              placeholder={t('plugins.checkin.runs.providerPlaceholder')}
              aria-label={t('plugins.checkin.runs.columns.provider')}
              options={runsProviderOptions}
              onChange={(value) => setProviderFilter(value ?? '')}
            />
            <Select<string>
              className={styles.filterSelect}
              value={sourceFilter || undefined}
              allowClear
              popupMatchSelectWidth={false}
              placeholder={t('plugins.checkin.runs.sourcePlaceholder')}
              aria-label={t('plugins.checkin.runs.columns.source')}
              options={sourceOptions}
              onChange={(value) => setSourceFilter(value ?? '')}
            />
            <Select<string>
              className={styles.filterSelect}
              value={outcomeFilter || undefined}
              allowClear
              popupMatchSelectWidth={false}
              placeholder={t('plugins.checkin.runs.outcomePlaceholder')}
              aria-label={t('plugins.checkin.runs.columns.outcome')}
              options={outcomeOptions}
              onChange={(value) => setOutcomeFilter(value ?? '')}
            />
            <Input
              allowClear
              className={styles.runsSearch}
              value={searchInput}
              prefix={<Search size={14} aria-hidden="true" />}
              placeholder={t('plugins.checkin.runs.searchPlaceholder')}
              onChange={(event) => setSearchInput(event.target.value)}
            />
          </div>
          <div className={styles.runsToolbarActions}>
            <Tooltip title={t('plugins.checkin.runs.refresh')}>
              <button
                type="button"
                className={styles.iconButton}
                aria-label={t('plugins.checkin.runs.refresh')}
                disabled={runsLoading}
                onClick={() => void fetchRuns()}
              >
                <RefreshCw
                  size={15}
                  className={runsLoading ? styles.spin : undefined}
                  aria-hidden="true"
                />
              </button>
            </Tooltip>
            <button
              type="button"
              className={`${styles.actionButton} ${styles.actionButtonDanger}`}
              disabled={clearingRuns || (runsTotal === 0 && runs.length === 0)}
              onClick={handleClearRuns}
            >
              <Trash2 size={14} aria-hidden="true" />
              <span>{t('plugins.checkin.runs.clear')}</span>
            </button>
          </div>
        </div>

        {runsError ? (
          <InlineNotice
            type="error"
            title={t('plugins.checkin.runs.loadFailed', { error: runsError })}
            action={(
              <button
                type="button"
                className={styles.linkButton}
                onClick={() => void fetchRuns()}
              >
                {t('plugins.checkin.retryAction')}
              </button>
            )}
          />
        ) : null}

        {runsLoading && runs.length === 0 ? (
          <div className={styles.loadingState}>
            <Loader2 size={16} className={styles.spin} aria-hidden="true" />
            <span>{t('plugins.checkin.loading')}</span>
          </div>
        ) : runsError && runs.length === 0 ? null : runs.length === 0 ? (
          <div className={styles.emptyState}>
            <span className={styles.emptyIcon}>
              <CalendarCheck size={22} aria-hidden="true" />
            </span>
            <div className={styles.emptyTitle}>
              {hasActiveFilters
                ? t('plugins.checkin.runs.emptyFilteredTitle')
                : t('plugins.checkin.runs.emptyTitle')}
            </div>
            <p className={styles.emptyDesc}>{t('plugins.checkin.runs.emptyDesc')}</p>
          </div>
        ) : (
          <div className={styles.runsTableScroll}>
            <div className={styles.runsTable}>
              <div className={`${styles.runsRow} ${styles.runsHeaderRow}`}>
                <span>{t('plugins.checkin.runs.columns.time')}</span>
                <span>{t('plugins.checkin.runs.columns.account')}</span>
                <span>{t('plugins.checkin.runs.columns.provider')}</span>
                <span>{t('plugins.checkin.runs.columns.source')}</span>
                <span>{t('plugins.checkin.runs.columns.outcome')}</span>
                <span>{t('plugins.checkin.runs.columns.message')}</span>
              </div>
              {runs.map((run) => {
                const timeText = formatBeijingDateTime(run.timestamp)
                  || run.timestamp
                  || run.beijingDay
                  || '—';
                const accountName = run.accountDisplayName?.trim() || run.accountKey;
                const showAccountKey = Boolean(run.accountKey)
                  && run.accountKey !== accountName;
                const providerName = providerNameById.get(run.providerId)
                  || run.providerName?.trim()
                  || run.providerId;
                const sourceText = runSourceLabel(run);
                const messageText = runMessageText(run);
                return (
                  <div key={run.id} className={styles.runsRow}>
                    <span className={styles.cellTime} title={timeText}>{timeText}</span>
                    <span className={styles.cellStack}>
                      <span className={styles.cellPrimary} title={accountName}>
                        {accountName}
                      </span>
                      {showAccountKey ? (
                        <span className={styles.cellSecondary} title={run.accountKey}>
                          {run.accountKey}
                        </span>
                      ) : null}
                    </span>
                    <span className={styles.cellEllipsis} title={providerName}>
                      {providerName}
                    </span>
                    <span className={styles.cellEllipsis} title={sourceText}>
                      {run.planName ? (
                        <Tooltip title={t('plugins.checkin.runs.plan', { plan: run.planName })}>
                          <span>{sourceText}</span>
                        </Tooltip>
                      ) : sourceText}
                    </span>
                    <span>
                      <span className={`${styles.outcomeBadge} ${outcomeClass(run.outcome)}`}>
                        {outcomeLabel(run.outcome)}
                      </span>
                    </span>
                    <span className={styles.cellMessage}>
                      {messageText ? (
                        <Tooltip title={messageText}>
                          <span className={styles.cellMessageText} tabIndex={0}>
                            {messageText}
                          </span>
                        </Tooltip>
                      ) : (
                        <span className={styles.cellMuted}>—</span>
                      )}
                    </span>
                  </div>
                );
              })}
            </div>
          </div>
        )}

        {runsTotal > 0 ? (
          <div className={styles.runsFooter}>
            <span>{t('plugins.checkin.runs.total', { total: runsTotal })}</span>
            {runs.length < runsTotal ? (
              <span>{t('plugins.checkin.runs.showingLimited', { shown: runs.length })}</span>
            ) : null}
          </div>
        ) : null}
      </div>
    );
  };

  const tabOptions: Array<{ value: CheckinOrchestrationTab; label: string }> = [
    { value: 'plans', label: t('plugins.checkin.tabs.plans') },
    { value: 'retry', label: t('plugins.checkin.tabs.retry') },
    { value: 'runs', label: t('plugins.checkin.tabs.runs') },
  ];

  return (
    <>
      <Modal
        open={open}
        onCancel={onClose}
        width="min(1140px, 94vw)"
        footer={null}
        title={t('plugins.checkin.title')}
        // Opened from the provider detail drawer (which closes in the same
        // tick); stay above the drawer while it animates out.
        zIndex={1100}
        rootClassName={`${styles.modalRoot} ${styles.workbenchModalRoot}`}
      >
        <div className={styles.content}>
          <div className={styles.topBar}>
            <SegmentedTabs<CheckinOrchestrationTab>
              value={activeTab}
              role="tablist"
              ariaLabel={t('plugins.checkin.title')}
              options={tabOptions}
              onChange={setActiveTab}
            />
            <div className={styles.topActions}>
              <AppButton
                size="md"
                icon={<Bell size={14} aria-hidden="true" />}
                onClick={() => setNotifyModalOpen(true)}
              >
                {t('plugins.checkin.notify.manageChannels')}
              </AppButton>
              <span className={styles.scheduleStatus}>
                <span className={`${styles.statusDot} ${statusDotClass}`} aria-hidden="true" />
                <span>{scheduleStatusText}</span>
              </span>
              <Switch
                size="small"
                checked={globalEnabled}
                loading={globalBusy}
                disabled={!snapshot || globalBusy}
                aria-label={t('plugins.accounts.autoCheckin')}
                onChange={(checked) => void handleToggleGlobal(checked)}
              />
              <Tooltip title={t('plugins.checkin.refresh')}>
                <button
                  type="button"
                  className={styles.iconButton}
                  aria-label={t('plugins.checkin.refresh')}
                  disabled={refreshing || loading}
                  onClick={() => void handleManualRefresh()}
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

          {loadError ? (
            <InlineNotice
              type={snapshot ? 'warning' : 'error'}
              title={t('plugins.checkin.loadFailed', { error: loadError })}
              action={(
                <button
                  type="button"
                  className={styles.linkButton}
                  disabled={refreshing || loading}
                  onClick={() => void handleManualRefresh()}
                >
                  {t('plugins.checkin.retryAction')}
                </button>
              )}
            />
          ) : null}

          {!snapshot && loading ? (
            <div className={styles.loadingState}>
              <Spin size="small" />
              <span>{t('plugins.checkin.loading')}</span>
            </div>
          ) : null}

          {!snapshot && !loading && !loadError ? (
            <div className={styles.emptyState}>
              <span className={styles.emptyIcon}>
                <CalendarCheck size={22} aria-hidden="true" />
              </span>
              <div className={styles.emptyTitle}>{t('plugins.checkin.plans.emptyTitle')}</div>
              <p className={styles.emptyDesc}>{t('plugins.checkin.plans.emptyDesc')}</p>
            </div>
          ) : null}

          {snapshot && activeTab === 'plans' ? renderPlansTab() : null}
          {snapshot && activeTab === 'retry' ? renderRetryTab() : null}
          {snapshot && activeTab === 'runs' ? renderRunsTab() : null}
        </div>
      </Modal>

      <CheckinPlanEditorModal
        open={open && editorOpen}
        plan={editingPlan}
        plans={snapshot?.config.plans ?? []}
        providers={providers}
        accounts={accounts}
        snapshot={snapshot}
        notifySettings={notifySettings}
        onOpenNotifySettings={() => setNotifyModalOpen(true)}
        onClose={() => {
          setEditorOpen(false);
          setEditingPlan(null);
        }}
        onSaved={handleEditorSaved}
      />

      <TaskNotifyModal
        open={open && notifyModalOpen}
        zIndex={1300}
        onClose={() => setNotifyModalOpen(false)}
        onSaved={(saved) => setNotifySettings(saved)}
      />
    </>
  );
};

export default CheckinOrchestrationModal;
