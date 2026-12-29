import React from 'react';
import { App, AppButton, Drawer, Dropdown, Input, Popover, Select, Spin, Switch, Tooltip } from '@/ui';
import {
  Brain,
  CalendarCheck,
  CheckCircle2,
  ChevronDown,
  Circle,
  CircleAlert,
  Clock,
  Eye,
  Gauge,
  GripVertical,
  Loader2,
  LogIn,
  LogOut,
  Network,
  Play,
  PlugZap,
  Puzzle,
  RefreshCw,
  Search,
  Send,
  Tag as TagIcon,
  Zap,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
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
  arrayMove,
  SortableContext,
  sortableKeyboardCoordinates,
  useSortable,
  verticalListSortingStrategy,
} from '@dnd-kit/sortable';
import { restrictToVerticalAxis } from '@dnd-kit/modifiers';
import { CSS } from '@dnd-kit/utilities';
import {
  checkPluginAccount,
  checkinPluginAccount,
  getPluginAccountUsage,
  openExternalUrl,
  reorderPluginAccounts,
  runPluginAccountAction,
  setPluginAccountEnabled,
  setPluginAccountProxy,
  setPluginProviderAccountStrategy,
  setPluginProviderAutoCheckin,
  setPluginProviderOption,
  setPluginProviderProxy,
  setPluginProviderTags,
  signOutPluginAccount,
  type ChannelRateLimitStatus,
  type ChannelScheduleStrategy,
  type CheckinAccountSlotView,
  type InstalledPluginRecord,
  type PluginAccountSummary,
  type PluginCardAction,
  type PluginCheckinResult,
  type PluginProviderOptionDeclaration,
  type PluginProviderRow,
  type PluginUsage,
  type ProxySelection,
  type RegisteredPluginAction,
  type RegisteredPluginPanel,
} from '@/services';
import { copyTextToClipboard } from '@/services/clipboardApi';
import { useProxyProfiles } from '@/features/settings/hooks/useProxyProfiles';
import {
  formatProxySelectionBadge,
  type ProxySelectionBadgeLabels,
} from '@/features/settings/utils/proxyPoolHelpers';
import {
  CHANNEL_SCHEDULE_STRATEGIES,
  normalizeChannelTags,
  pluginAccountStrategyLabel,
} from '../utils/customChannelHelpers';
import {
  invalidatePluginProvidersCache,
  refreshPluginProvidersShared,
} from '../utils/providerCache';
import {
  formatRateLimitSummaryChips,
} from '../utils/rateLimitHelpers';
import {
  buildPluginQuotaRows,
  formatContextWindow,
  formatDateTime,
  formatPluginError,
  getCountdownParts,
  getPluginPageTitle,
  getProtocolLabel,
  isMeaningfulExpiryDate,
  pickLocalizedText,
  pluginModelSupportsChat,
  type PluginQuotaRow,
} from '../utils/pluginFormatters';
import { usePluginBridgeTheme } from '../utils/pluginPageTheme';
import AddPluginToCliModal from './AddPluginToCliModal';
import ChannelProxySelect from './ChannelProxySelect';
import ChannelTagsInput from './ChannelTagsInput';
import PluginIcon from './PluginIcon';
import PluginLoginModal from './PluginLoginModal';
import PluginPanelSlot from './PluginPanelSlot';
import styles from './PluginAccountsView.module.less';

const normalizeProxySelection = (
  selection: ProxySelection | null | undefined,
): ProxySelection => {
  if (!selection || selection.mode === 'inherit') {
    return { mode: 'inherit', proxyId: null };
  }
  if (selection.mode === 'profile') {
    return { mode: 'profile', proxyId: selection.proxyId ?? null };
  }
  return { mode: selection.mode, proxyId: null };
};

const sameProxySelection = (
  left: ProxySelection | null | undefined,
  right: ProxySelection | null | undefined,
): boolean => {
  const normalizedLeft = normalizeProxySelection(left);
  const normalizedRight = normalizeProxySelection(right);
  return normalizedLeft.mode === normalizedRight.mode
    && (normalizedLeft.proxyId ?? null) === (normalizedRight.proxyId ?? null);
};

interface PluginProviderDetailDrawerProps {
  open: boolean;
  provider: PluginProviderRow | null;
  /** Every signed-in account; filtered to this provider inside. */
  accounts: PluginAccountSummary[];
  installedPlugins: InstalledPluginRecord[];
  /** Existing tags across channels, offered as autocomplete suggestions. */
  allTags?: string[];
  providerActions?: RegisteredPluginAction[];
  onTriggerAction?: (
    action: RegisteredPluginAction,
    provider: { id: string; name: string },
  ) => void;
  panels?: RegisteredPluginPanel[];
  onPanelOptionsChanged?: (pluginId: string, options: Record<string, unknown>) => void;
  onOpenInstall?: (packageName: string) => void;
  /** Open the batch model-test dialog for this channel. */
  onOpenModelTest?: (provider: PluginProviderRow) => void;
  /** Live rate limit status snapshot for this channel, when configured. */
  rateLimitStatus?: ChannelRateLimitStatus | null;
  /** Open the channel rate limit modal. */
  onOpenRateLimit?: (provider: PluginProviderRow) => void;
  onDataChanged: () => Promise<void>;
  /** Re-read accounts after a sign-out or an enable toggle. */
  onAccountsChanged: () => void | Promise<void>;
  /** Unified post-sign-in refresh; falls back to accounts + shared data. */
  onAccountSignedIn?: () => void;
  /** Re-read plugin providers after a model refresh. */
  onProvidersChanged: () => void | Promise<void>;
  /** Patch the parent's provider row after a channel-level switch. */
  onProviderAutoCheckinChanged: (providerId: string, enabled: boolean) => void;
  /** Today's scheduled slots for this channel from the check-in snapshot. */
  checkinSlots?: CheckinAccountSlotView[];
  /** Effective window label such as `07:00–07:30`. */
  checkinWindowLabel?: string | null;
  /** Open the orchestration modal focused on check-in scheduling. */
  onOpenCheckinOrchestration?: (providerId: string) => void;
  /** Patch the parent's provider row after the account strategy changes. */
  onProviderAccountStrategyChanged?: (
    providerId: string,
    strategy: ChannelScheduleStrategy,
  ) => void;
  /** Patch the parent's provider row after its tags change. */
  onProviderTagsChanged?: (providerId: string, tags: string[]) => void;
  /** Patch the parent's provider row after its channel proxy changes. */
  onProviderProxyChanged?: (providerId: string, proxy: ProxySelection | null) => void;
  /** Patch one account row after its proxy override changes. */
  onAccountProxyChanged?: (
    providerId: string,
    account: string,
    proxy: ProxySelection | null,
  ) => void;
  /** Replace one provider's account slice after a drag reorder. */
  onAccountsReordered?: (providerId: string, nextAccounts: PluginAccountSummary[]) => void;
  onClose: () => void;
  /** Bumped by the row's "refresh usage" action. */
  usageRefreshNonce: number;
}

interface SortableAccountShellProps {
  accountKey: string;
  disabled: boolean;
  dragHandleLabel: string;
  children: (dragHandle: React.ReactNode) => React.ReactNode;
}

/**
 * One draggable account card. The hook must run for every account, so a
 * single-account channel mounts the same shell with dragging disabled and
 * renders no handle.
 */
const SortableAccountShell: React.FC<SortableAccountShellProps> = ({
  accountKey,
  disabled,
  dragHandleLabel,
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
    id: accountKey,
    disabled: { draggable: disabled, droppable: disabled },
  });

  const dragHandle = disabled ? null : (
    <button
      ref={setActivatorNodeRef}
      type="button"
      className={styles.accountDragHandle}
      aria-label={dragHandleLabel}
      {...attributes}
      {...listeners}
    >
      <GripVertical size={14} aria-hidden="true" />
    </button>
  );

  return (
    <div
      ref={setNodeRef}
      className={`${styles.accountSortable} ${
        isDragging ? styles.accountSortableDragging : ''
      }`}
      style={{
        transform: CSS.Transform.toString(transform),
        transition,
      }}
    >
      {children(dragHandle)}
    </div>
  );
};

const PluginProviderDetailDrawer: React.FC<PluginProviderDetailDrawerProps> = ({
  open,
  provider,
  accounts,
  installedPlugins,
  allTags = [],
  providerActions,
  onTriggerAction,
  panels,
  onPanelOptionsChanged,
  onOpenInstall,
  onOpenModelTest,
  rateLimitStatus = null,
  onOpenRateLimit,
  onDataChanged,
  onAccountsChanged,
  onAccountSignedIn,
  onProvidersChanged,
  onProviderAutoCheckinChanged,
  checkinSlots,
  checkinWindowLabel,
  onOpenCheckinOrchestration,
  onProviderAccountStrategyChanged,
  onProviderTagsChanged,
  onProviderProxyChanged,
  onAccountProxyChanged,
  onAccountsReordered,
  onClose,
  usageRefreshNonce,
}) => {
  const { t, i18n } = useTranslation();
  const { message, modal } = App.useApp();
  const bridgeTheme = usePluginBridgeTheme();

  const [modelsRefreshing, setModelsRefreshing] = React.useState(false);
  const [usageByAccount, setUsageByAccount] = React.useState<Record<string, PluginUsage>>({});
  const [usageErrors, setUsageErrors] = React.useState<Record<string, string>>({});
  const [usageLoadingAccounts, setUsageLoadingAccounts] = React.useState<Record<string, boolean>>({});
  const [usageBusy, setUsageBusy] = React.useState(false);
  const [checkinResults, setCheckinResults] = React.useState<Record<string, PluginCheckinResult>>({});
  const [checkinBusy, setCheckinBusy] = React.useState(false);
  const [cardActionBusyKey, setCardActionBusyKey] = React.useState<string | null>(null);
  const [checkBusyAccount, setCheckBusyAccount] = React.useState<string | null>(null);
  const [accountBusyKey, setAccountBusyKey] = React.useState<string | null>(null);
  const [providerAutoCheckinBusy, setProviderAutoCheckinBusy] = React.useState(false);
  const [providerTagsBusy, setProviderTagsBusy] = React.useState(false);
  const [providerProxyBusy, setProviderProxyBusy] = React.useState(false);
  const [accountProxyBusyKey, setAccountProxyBusyKey] = React.useState<string | null>(null);
  const [accountProxyOpenKey, setAccountProxyOpenKey] = React.useState<string | null>(null);
  const [loginProvider, setLoginProvider] = React.useState<PluginProviderRow | null>(null);
  const [addToCliOpen, setAddToCliOpen] = React.useState(false);
  const [providerOptionValues, setProviderOptionValues] = React.useState<
    Record<string, Record<string, boolean>>
  >({});
  const [modelSearch, setModelSearch] = React.useState('');
  const [accountStrategyOverride, setAccountStrategyOverride] = React.useState<
    ChannelScheduleStrategy | null
  >(null);
  const [accountStrategyBusy, setAccountStrategyBusy] = React.useState(false);
  const [reorderingAccounts, setReorderingAccounts] = React.useState(false);

  const autoFetchedUsageRef = React.useRef(new Set<string>());
  const lastUsageNonceRef = React.useRef(usageRefreshNonce);
  const accountListRef = React.useRef<HTMLDivElement>(null);

  const providerAccounts = React.useMemo(() => {
    if (!provider) return [];
    return accounts.filter((account) => account.provider === provider.id);
  }, [accounts, provider]);

  const {
    profiles: proxyProfiles,
    loading: proxyProfilesLoading,
    loadFailed: proxyProfilesLoadFailed,
  } = useProxyProfiles(open && Boolean(provider));

  const accountProxyBadgeLabels = React.useMemo<ProxySelectionBadgeLabels>(() => ({
    inherit: t('plugins.channelProxy.inheritBadgeChannel'),
    system: t('plugins.channelProxy.modeSystem'),
    direct: t('plugins.channelProxy.modeDirect'),
    profile: t('plugins.accounts.proxy.badgeProfile'),
    profileDisabled: t('plugins.accounts.proxy.badgeProfileDisabled'),
    profileMissing: t('plugins.accounts.proxy.badgeProfileMissing'),
  }), [t]);

  const providerTags = React.useMemo(
    () => normalizeChannelTags(provider?.tags),
    [provider?.tags],
  );

  const providerRateLimitChips = React.useMemo(() => formatRateLimitSummaryChips(
    provider?.rateLimit ?? null,
    rateLimitStatus,
    {
      concurrency: t('plugins.accounts.rateLimit.dimension.concurrency'),
      modelRules: t('plugins.accounts.rateLimit.modelRulesChip'),
    },
  ), [provider?.rateLimit, rateLimitStatus, t]);

  const singleAccountLocked = Boolean(provider?.single) && providerAccounts.length > 0;
  const canReorderAccounts = providerAccounts.length > 1;
  const accountStrategy = accountStrategyOverride
    ?? provider?.accountStrategy
    ?? 'round_robin';
  const accountStrategyOptions = React.useMemo(() => CHANNEL_SCHEDULE_STRATEGIES.map(
    (value) => ({ value, label: pluginAccountStrategyLabel(t, value) }),
  ), [t]);

  const accountSensors = useSensors(
    useSensor(PointerSensor),
    useSensor(KeyboardSensor, { coordinateGetter: sortableKeyboardCoordinates }),
  );

  const providerMenuActions = React.useMemo(
    () => (providerActions ?? []).filter((action) => action.menu === 'provider'),
    [providerActions],
  );

  const panelContextExtra = React.useMemo(
    () => (provider
      ? {
        provider: {
          id: provider.id,
          name: provider.name || provider.id,
        },
      }
      : {}),
    [provider],
  );

  React.useEffect(() => {
    setModelSearch('');
    setAccountStrategyOverride(null);
    setAccountStrategyBusy(false);
    setProviderTagsBusy(false);
    setProviderProxyBusy(false);
    setAccountProxyBusyKey(null);
    setAccountProxyOpenKey(null);
    setReorderingAccounts(false);
  }, [provider?.id]);

  // Seed the persisted switch values once per provider; declarations only
  // fill keys the backend has never stored, so an explicit `false` survives.
  React.useEffect(() => {
    if (!provider) {
      return;
    }
    setProviderOptionValues((current) => {
      if (current[provider.id]) {
        return current;
      }
      const declaredDefaults = Object.fromEntries(
        provider.options.map((option) => [option.key, option.default]),
      );
      return {
        ...current,
        [provider.id]: {
          ...declaredDefaults,
          ...(provider.optionValues ?? {}),
        },
      };
    });
  }, [provider]);

  const quotaRowsByAccount = React.useMemo(() => {
    const next: Record<string, PluginQuotaRow[]> = {};
    for (const account of providerAccounts) {
      next[account.account] = buildPluginQuotaRows(
        usageByAccount[account.account],
        i18n.language,
      );
    }
    return next;
  }, [i18n.language, providerAccounts, usageByAccount]);

  // Re-seed cached usage when the parent reloads accounts.
  React.useEffect(() => {
    setUsageByAccount((current) => {
      let changed = false;
      const next = { ...current };
      for (const account of providerAccounts) {
        if (account.quota && !next[account.account]) {
          next[account.account] = account.quota;
          changed = true;
        }
      }
      return changed ? next : current;
    });
  }, [providerAccounts]);

  // A divider only separates quota groups that share a visual row; the strip
  // wraps, so CSS cannot know which item starts a line. Measure after every
  // commit (countdown text changes width), and observe size changes too.
  React.useLayoutEffect(() => {
    const list = accountListRef.current;
    if (!list || !open) return;

    const strips = Array.from(list.querySelectorAll<HTMLElement>('[data-quota-strip]'));
    const markRowStarts = () => {
      for (const strip of strips) {
        let previousCenter: number | null = null;
        for (const item of strip.querySelectorAll<HTMLElement>('[data-quota-item]')) {
          const bounds = item.getBoundingClientRect();
          const center = bounds.top + bounds.height / 2;
          const startsRow = previousCenter === null || Math.abs(center - previousCenter) > 1.5;
          if (startsRow) {
            item.dataset.quotaRowStart = 'true';
          } else {
            delete item.dataset.quotaRowStart;
          }
          previousCenter = center;
        }
      }
    };

    markRowStarts();
    const observer = new ResizeObserver(markRowStarts);
    for (const strip of strips) {
      observer.observe(strip);
    }
    return () => observer.disconnect();
  });

  const filteredModels = React.useMemo(() => {
    const models = provider?.models ?? [];
    const needle = modelSearch.trim().toLowerCase();
    if (!needle) return models;
    return models.filter((model) =>
      `${model.id} ${model.name}`.toLowerCase().includes(needle),
    );
  }, [modelSearch, provider?.models]);

  const formatCountdown = (iso: string) => {
    const parts = getCountdownParts(iso);
    if (!parts) return '';
    if (parts.unit === 'day') {
      return t('plugins.units.day', { value: parts.value });
    }
    if (parts.unit === 'hour') {
      return t('plugins.units.hour', { value: parts.value });
    }
    return t('plugins.units.minute', { value: parts.value });
  };

  const refreshUsage = React.useCallback(async (accountKeys?: string[], silent = false, asked = false) => {
    if (!provider) return;
    const providerId = provider.id;
    const keys = accountKeys
      ?? providerAccounts.filter((account) => account.enabled).map((account) => account.account);
    if (keys.length === 0) return;
    setUsageBusy(true);
    setUsageLoadingAccounts((current) => {
      const next = { ...current };
      for (const accountKey of keys) {
        next[accountKey] = true;
      }
      return next;
    });
    const results = await Promise.all(keys.map(async (accountKey) => {
      try {
        return {
          accountKey,
          usage: await getPluginAccountUsage(
            providerId,
            accountKey,
            null,
            asked ? { asked: true } : undefined,
          ),
          error: '',
        };
      } catch (error) {
        return { accountKey, usage: null, error: formatPluginError(error) };
      }
    }));
    setUsageByAccount((current) => {
      const next = { ...current };
      for (const result of results) {
        if (result.usage) next[result.accountKey] = result.usage;
      }
      return next;
    });
    setUsageErrors((current) => {
      const next = { ...current };
      for (const result of results) {
        if (result.error) next[result.accountKey] = result.error;
        else delete next[result.accountKey];
      }
      return next;
    });
    setUsageLoadingAccounts((current) => {
      const next = { ...current };
      for (const accountKey of keys) {
        delete next[accountKey];
      }
      return next;
    });
    setUsageBusy(false);
    if (results.some((result) => result.usage)) {
      // Usage snapshots are persisted by the backend; re-read accounts so the
      // main table's "balance / quota" column reflects the fresh numbers.
      void onAccountsChanged();
    }
    if (!silent) {
      const failed = results.filter((result) => result.error).length;
      if (failed > 0) {
        message.warning(t('plugins.accounts.usagePartialFailed', { count: failed }));
      } else {
        message.success(t('plugins.accounts.usageRefreshed'));
      }
    }
  }, [message, onAccountsChanged, provider, providerAccounts, t]);

  React.useEffect(() => {
    if (!open || !provider?.usage) {
      return;
    }
    const pendingKeys = providerAccounts
      .filter((account) => {
        if (!account.enabled) return false;
        return !autoFetchedUsageRef.current.has(`${provider.id}:${account.account}`);
      })
      .map((account) => account.account);
    if (pendingKeys.length === 0) {
      return;
    }
    for (const accountKey of pendingKeys) {
      autoFetchedUsageRef.current.add(`${provider.id}:${accountKey}`);
    }
    void refreshUsage(pendingKeys, true);
  }, [open, provider, providerAccounts, refreshUsage]);

  // The row's overflow menu can ask for a manual usage refresh while the
  // drawer is already open; a nonce bump keeps this one-shot.
  React.useEffect(() => {
    if (!open || !provider?.usage) {
      return;
    }
    if (usageRefreshNonce === lastUsageNonceRef.current) {
      return;
    }
    lastUsageNonceRef.current = usageRefreshNonce;
    const prefix = `${provider.id}:`;
    for (const key of Array.from(autoFetchedUsageRef.current)) {
      if (key.startsWith(prefix)) {
        autoFetchedUsageRef.current.delete(key);
      }
    }
    void refreshUsage(undefined, false, true);
  }, [open, provider, refreshUsage, usageRefreshNonce]);

  React.useEffect(() => {
    if (!open) {
      setLoginProvider(null);
      setAddToCliOpen(false);
    }
  }, [open]);

  const runCheckin = async (accountKeys?: string[]) => {
    if (!provider) return;
    const keys = accountKeys
      ?? providerAccounts.filter((account) => account.enabled).map((account) => account.account);
    if (keys.length === 0) return;
    setCheckinBusy(true);
    const results = await Promise.all(keys.map(async (accountKey) => {
      try {
        return {
          accountKey,
          result: await checkinPluginAccount(provider.id, accountKey),
        };
      } catch (error) {
        return {
          accountKey,
          result: {
            outcome: 'failed',
            credit: 0,
            streak: 0,
            message: formatPluginError(error),
            until: '',
          } satisfies PluginCheckinResult,
        };
      }
    }));
    setCheckinResults((current) => {
      const next = { ...current };
      for (const result of results) {
        next[result.accountKey] = result.result;
      }
      return next;
    });
    setCheckinBusy(false);
    const claimed = results.filter((result) => result.result.outcome === 'claimed').length;
    const done = results.filter((result) => result.result.outcome === 'done').length;
    const failed = results.filter((result) =>
      result.result.outcome === 'failed' || result.result.outcome === 'captcha',
    ).length;
    const actionRequired = results.filter(
      (result) => result.result.outcome === 'action_required',
    ).length;
    if (actionRequired > 0) {
      message.warning(t('plugins.accounts.checkinSummaryActionRequired', {
        claimed,
        done,
        failed,
        actionRequired,
      }));
    } else {
      message.success(t('plugins.accounts.checkinSummary', { claimed, done, failed }));
    }
  };

  const handleCheck = async (account: PluginAccountSummary) => {
    if (!provider) return;
    setCheckBusyAccount(account.account);
    try {
      const result = await checkPluginAccount(provider.id, account.account);
      if (result.usage) {
        setUsageByAccount((current) => ({
          ...current,
          [account.account]: result.usage as PluginUsage,
        }));
        void onAccountsChanged();
      }
      if (result.refused) {
        message.warning(t('plugins.accounts.checkRefused', { reason: result.refused }));
      } else {
        message.success(t('plugins.accounts.checkOk'));
      }
    } catch (error) {
      message.error(
        t('plugins.accounts.checkFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setCheckBusyAccount(null);
    }
  };

  const handleSignOut = (account: PluginAccountSummary) => {
    if (!provider) return;
    modal.confirm({
      title: t('plugins.accounts.signOutConfirmTitle'),
      content: t('plugins.accounts.signOutConfirmContent', {
        account: account.displayName || account.account,
      }),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          await signOutPluginAccount(provider.id, account.account);
          message.success(t('plugins.accounts.signOutSuccess'));
          await onAccountsChanged();
          await onDataChanged();
        } catch (error) {
          message.error(
            t('plugins.accounts.actionFailed', { error: formatPluginError(error) }),
          );
        }
      },
    });
  };

  const handleAccountToggle = async (account: PluginAccountSummary, enabled: boolean) => {
    if (!provider) return;
    setAccountBusyKey(account.account);
    const plugin = installedPlugins.find((entry) => entry.providers.includes(provider.id));
    try {
      await setPluginAccountEnabled({
        account: account.account,
        pluginId: plugin?.id ?? provider.id,
        provider: provider.id,
        displayName: account.displayName || null,
        enabled,
      });
      message.success(t('plugins.accounts.toggleAccountSuccess'));
      await onAccountsChanged();
    } catch (error) {
      message.error(
        t('plugins.accounts.actionFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setAccountBusyKey(null);
    }
  };

  const handleProviderTagsChange = async (nextTags: string[]) => {
    if (!provider || providerTagsBusy) {
      return;
    }
    const previousTags = providerTags;
    const normalizedNext = normalizeChannelTags(nextTags);
    if (
      previousTags.length === normalizedNext.length
      && previousTags.every((tag, index) => tag === normalizedNext[index])
    ) {
      return;
    }
    const providerId = provider.id;
    setProviderTagsBusy(true);
    onProviderTagsChanged?.(providerId, normalizedNext);
    invalidatePluginProvidersCache();
    try {
      const saved = await setPluginProviderTags(providerId, normalizedNext);
      invalidatePluginProvidersCache();
      onProviderTagsChanged?.(providerId, normalizeChannelTags(saved));
    } catch (error) {
      onProviderTagsChanged?.(providerId, previousTags);
      message.error(
        t('plugins.accounts.tags.saveFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setProviderTagsBusy(false);
    }
  };

  const handleProviderProxyChange = async (nextProxy: ProxySelection) => {
    if (!provider || providerProxyBusy) {
      return;
    }
    const previousProxy = provider.proxy ?? null;
    if (sameProxySelection(previousProxy, nextProxy)) {
      return;
    }
    const providerId = provider.id;
    setProviderProxyBusy(true);
    onProviderProxyChanged?.(providerId, nextProxy);
    invalidatePluginProvidersCache();
    try {
      await setPluginProviderProxy(providerId, nextProxy);
      invalidatePluginProvidersCache();
      const normalizedNext = nextProxy.mode === 'inherit' ? null : nextProxy;
      onProviderProxyChanged?.(providerId, normalizedNext);
      message.success(t('plugins.accounts.proxy.saved'));
    } catch (error) {
      onProviderProxyChanged?.(providerId, previousProxy);
      message.error(
        t('plugins.accounts.proxy.saveFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setProviderProxyBusy(false);
    }
  };

  const handleAccountProxyChange = async (
    account: PluginAccountSummary,
    nextProxy: ProxySelection,
  ) => {
    if (!provider || accountProxyBusyKey) {
      return;
    }
    const previousProxy = account.proxy ?? null;
    if (sameProxySelection(previousProxy, nextProxy)) {
      return;
    }
    const providerId = provider.id;
    const accountKey = account.account;
    setAccountProxyBusyKey(accountKey);
    onAccountProxyChanged?.(providerId, accountKey, nextProxy);
    try {
      await setPluginAccountProxy(providerId, accountKey, nextProxy);
      const normalizedNext = nextProxy.mode === 'inherit' ? null : nextProxy;
      onAccountProxyChanged?.(providerId, accountKey, normalizedNext);
      message.success(t('plugins.accounts.proxy.saved'));
      await onAccountsChanged();
    } catch (error) {
      onAccountProxyChanged?.(providerId, accountKey, previousProxy);
      message.error(
        t('plugins.accounts.proxy.saveFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setAccountProxyBusyKey(null);
    }
  };

  const handleProviderAutoCheckinToggle = async (enabled: boolean) => {
    if (!provider) return;
    setProviderAutoCheckinBusy(true);
    try {
      await setPluginProviderAutoCheckin(provider.id, enabled);
      // The shared listing carries the merged `autoCheckin`; drop it so a
      // reload inside the TTL cannot restore the old value.
      invalidatePluginProvidersCache();
      onProviderAutoCheckinChanged(provider.id, enabled);
      message.success(t('plugins.accounts.autoCheckinSuccess'));
    } catch (error) {
      message.error(
        t('plugins.accounts.autoCheckinFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setProviderAutoCheckinBusy(false);
    }
  };

  const handleAccountStrategyChange = async (nextStrategy: ChannelScheduleStrategy) => {
    if (!provider || accountStrategyBusy || nextStrategy === accountStrategy) {
      return;
    }
    const previousStrategy = accountStrategy;
    setAccountStrategyOverride(nextStrategy);
    onProviderAccountStrategyChanged?.(provider.id, nextStrategy);
    setAccountStrategyBusy(true);
    try {
      const saved = await setPluginProviderAccountStrategy(provider.id, nextStrategy);
      // The shared listing carries the merged `accountStrategy`; drop it so a
      // reload inside the TTL cannot restore the old value.
      invalidatePluginProvidersCache();
      setAccountStrategyOverride(saved);
      onProviderAccountStrategyChanged?.(provider.id, saved);
      message.success(t('plugins.accounts.accountStrategySuccess'));
    } catch (error) {
      setAccountStrategyOverride(previousStrategy);
      onProviderAccountStrategyChanged?.(provider.id, previousStrategy);
      message.error(
        t('plugins.accounts.accountStrategyFailed', {
          error: formatPluginError(error),
        }),
      );
    } finally {
      setAccountStrategyBusy(false);
    }
  };

  const handleAccountDragEnd = async (event: DragEndEvent) => {
    if (!provider || reorderingAccounts) {
      return;
    }
    const { active, over } = event;
    if (!over || active.id === over.id) {
      return;
    }
    const oldIndex = providerAccounts.findIndex(
      (account) => account.account === active.id,
    );
    const newIndex = providerAccounts.findIndex(
      (account) => account.account === over.id,
    );
    if (oldIndex < 0 || newIndex < 0) {
      return;
    }

    const previousAccounts = providerAccounts;
    const nextAccounts = arrayMove(providerAccounts, oldIndex, newIndex);
    const pluginId = installedPlugins.find(
      (entry) => entry.providers.includes(provider.id),
    )?.id ?? provider.id;
    setReorderingAccounts(true);
    onAccountsReordered?.(provider.id, nextAccounts);
    try {
      const saved = await reorderPluginAccounts(
        provider.id,
        pluginId,
        nextAccounts.map((account) => account.account),
      );
      if (saved.length > 0) {
        onAccountsReordered?.(provider.id, saved);
      }
      await onDataChanged();
      message.success(t('plugins.accounts.reorderSuccess'));
    } catch (error) {
      onAccountsReordered?.(provider.id, previousAccounts);
      message.error(
        t('plugins.accounts.reorderFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setReorderingAccounts(false);
    }
  };

  const copyModelId = async (modelId: string) => {
    try {
      await copyTextToClipboard(modelId);
      message.success(t('plugins.accounts.modelIdCopied'));
    } catch (error) {
      message.error(
        t('plugins.accounts.modelIdCopyFailed', { error: formatPluginError(error) }),
      );
    }
  };

  const handleRefreshModels = async () => {
    setModelsRefreshing(true);
    try {
      await refreshPluginProvidersShared();
      await onProvidersChanged();
      message.success(t('plugins.accounts.modelsRefreshed'));
    } catch (error) {
      message.error(
        t('plugins.accounts.modelsRefreshFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setModelsRefreshing(false);
    }
  };

  const applyProviderOption = async (
    option: PluginProviderOptionDeclaration,
    checked: boolean,
  ) => {
    if (!provider) return;
    const current = providerOptionValues[provider.id]
      ?? Object.fromEntries(provider.options.map((entry) => [entry.key, entry.default]));
    const next = { ...current, [option.key]: checked };
    setProviderOptionValues((values) => ({
      ...values,
      [provider.id]: next,
    }));
    try {
      await setPluginProviderOption(provider.id, next);
      // The shared listing carries the merged `optionValues`; drop it so a
      // reload inside the TTL cannot restore the old value.
      invalidatePluginProvidersCache();
    } catch (error) {
      setProviderOptionValues((values) => ({
        ...values,
        [provider.id]: current,
      }));
      message.error(
        t('plugins.accounts.optionSaveFailed', { error: formatPluginError(error) }),
      );
    }
  };

  const handleProviderOptionToggle = (
    option: PluginProviderOptionDeclaration,
    checked: boolean,
  ) => {
    const confirmText = pickLocalizedText(option.confirms, option.confirm, i18n.language);
    const label = pickLocalizedText(option.labels, option.label, i18n.language);
    if (!confirmText) {
      void applyProviderOption(option, checked);
      return;
    }
    modal.confirm({
      title: t('plugins.accounts.optionConfirmTitle', { label }),
      content: confirmText,
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      onOk: () => applyProviderOption(option, checked),
    });
  };

  const checkinStatusText = (result: PluginCheckinResult) => {
    if (result.outcome === 'claimed') {
      return t('plugins.accounts.checkinClaimed', {
        credit: result.credit,
        streak: result.streak,
      });
    }
    if (result.outcome === 'done') {
      return t('plugins.accounts.checkinDone');
    }
    if (result.outcome === 'ineligible') {
      return t('plugins.accounts.checkinIneligible');
    }
    if (result.outcome === 'inactive') {
      return t('plugins.accounts.checkinInactive');
    }
    if (result.outcome === 'captcha') {
      return t('plugins.accounts.checkinCaptcha');
    }
    if (result.outcome === 'action_required') {
      return t('plugins.accounts.checkinActionRequired');
    }
    return t('plugins.accounts.checkinFailed');
  };

  const checkinStatusClass = (result: PluginCheckinResult) => {
    if (result.outcome === 'claimed' || result.outcome === 'done') {
      return styles.checkinSuccess;
    }
    if (result.outcome === 'failed' || result.outcome === 'captcha') {
      return styles.checkinError;
    }
    return styles.checkinWarning;
  };

  const checkinOutcomeLabel = (outcome: string | null | undefined) => {
    if (outcome === 'claimed') return t('plugins.accounts.checkinOutcomeClaimed');
    if (outcome === 'done') return t('plugins.accounts.checkinOutcomeDone');
    if (outcome === 'ineligible') return t('plugins.accounts.checkinOutcomeIneligible');
    if (outcome === 'inactive') return t('plugins.accounts.checkinOutcomeInactive');
    if (outcome === 'captcha') return t('plugins.accounts.checkinOutcomeCaptcha');
    if (outcome === 'action_required') return t('plugins.accounts.checkinOutcomeActionRequired');
    if (outcome === 'failed') return t('plugins.accounts.checkinOutcomeFailed');
    return t('plugins.accounts.checkinOutcomeUnknown');
  };

  const runCardAction = async (
    account: PluginAccountSummary,
    action: PluginCardAction,
  ) => {
    if (!provider) {
      return;
    }
    const providerId = provider.id;
    const accountKey = account.account;
    const actionLabel = pickLocalizedText(action.labels, action.label, i18n.language);
    const confirmText = pickLocalizedText(action.confirms, action.confirm, i18n.language);
    const execute = async () => {
      const busyKey = `${accountKey}:${action.id}`;
      setCardActionBusyKey(busyKey);
      try {
        const result = await runPluginAccountAction(providerId, accountKey, action.id);
        const resultText = pickLocalizedText(result.messages, result.message, i18n.language);
        if (resultText) {
          message.success(resultText);
        } else {
          message.success(t('plugins.accounts.cardActionDone'));
        }
        if (result.url) {
          try {
            await openExternalUrl(result.url);
          } catch (error) {
            message.warning(
              t('plugins.accounts.actionFailed', { error: formatPluginError(error) }),
            );
          }
        }
        await refreshUsage([accountKey], true, true);
      } catch (error) {
        message.error(
          t('plugins.accounts.actionFailed', { error: formatPluginError(error) }),
        );
      } finally {
        setCardActionBusyKey(null);
      }
    };
    if (!confirmText) {
      await execute();
      return;
    }
    modal.confirm({
      title: t('plugins.accounts.cardActionConfirmTitle', { label: actionLabel }),
      content: confirmText,
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      onOk: execute,
    });
  };

  const providerName = provider?.name || provider?.id || '';
  const providerSpec = provider?.spec || provider?.npm || '';

  const autoCheckinScheduleText = React.useMemo(() => {
    if (!provider?.checkin || !provider.autoCheckin) {
      return '';
    }
    const scheduleWindow = checkinWindowLabel
      || (checkinSlots && checkinSlots.length > 0
        ? `${checkinSlots[0].windowStart}–${checkinSlots[0].windowEnd}`
        : null);
    if (!scheduleWindow) {
      return '';
    }
    const uniqueTimes = [...new Set(
      (checkinSlots ?? [])
        .map((slot) => slot.scheduledTime.trim())
        .filter(Boolean),
    )].sort();
    if (uniqueTimes.length === 0) {
      return t('plugins.checkin.drawerScheduleNoAccounts', { window: scheduleWindow });
    }
    const separator = t('plugins.checkin.listSeparator');
    const shownTimes = uniqueTimes.slice(0, 3).join(separator)
      + (uniqueTimes.length > 3 ? ` +${uniqueTimes.length - 3}` : '');
    return t('plugins.checkin.drawerSchedule', {
      window: scheduleWindow,
      times: shownTimes,
    });
  }, [checkinSlots, checkinWindowLabel, provider?.autoCheckin, provider?.checkin, t]);

  return (
    <Drawer
      open={open && Boolean(provider)}
      size={760}
      onClose={onClose}
      rootClassName={styles.drawerRoot}
      title={null}
      styles={{ body: { padding: 16 } }}
    >
      {provider ? (
        <div className={styles.drawerContent}>
          <div className={styles.detailHeader}>
            <div className={styles.detailHeaderMain}>
              <PluginIcon icon={provider.icon} name={providerName} size={32} />
              <div className={styles.detailHeading}>
                <h2 className={styles.detailTitle}>{providerName}</h2>
                <div className={styles.detailMeta}>
                  {providerSpec ? (
                    <>
                      <span className={styles.detailSpec} title={providerSpec}>
                        {providerSpec}
                      </span>
                      <span aria-hidden="true">·</span>
                    </>
                  ) : null}
                  <span>
                    {t('plugins.accounts.signedInCount', { count: providerAccounts.length })}
                  </span>
                </div>
              </div>
              {/* Disabled native buttons swallow pointer events, so the tooltip
                  needs a wrapper span to explain the single-account lock. */}
              <Tooltip
                title={singleAccountLocked ? t('plugins.accounts.singleAccountHint') : ''}
              >
                <span className={styles.actionTooltipWrap}>
                  <button
                    type="button"
                    className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
                    disabled={singleAccountLocked}
                    onClick={() => setLoginProvider(provider)}
                  >
                    <LogIn size={15} aria-hidden="true" />
                    <span>{t('plugins.accounts.login')}</span>
                  </button>
                </span>
              </Tooltip>
            </div>
            <div className={styles.detailActions}>
              <button
                type="button"
                className={styles.actionButton}
                disabled={providerAccounts.length === 0}
                title={
                  providerAccounts.length === 0
                    ? t('plugins.addToCli.needAccount')
                    : undefined
                }
                onClick={() => setAddToCliOpen(true)}
              >
                <Send size={15} aria-hidden="true" />
                <span>{t('plugins.addToCli.button')}</span>
              </button>
              {onOpenModelTest ? (
                <button
                  type="button"
                  className={styles.actionButton}
                  disabled={!(provider.models ?? []).some(pluginModelSupportsChat)}
                  title={
                    !(provider.models ?? []).some(pluginModelSupportsChat)
                      ? t('plugins.accounts.modelTest.noChatModels')
                      : undefined
                  }
                  onClick={() => onOpenModelTest(provider)}
                >
                  <Play size={15} aria-hidden="true" />
                  <span>{t('plugins.accounts.modelTest.action')}</span>
                </button>
              ) : null}
              <button
                type="button"
                className={styles.actionButton}
                disabled={modelsRefreshing}
                onClick={() => void handleRefreshModels()}
              >
                <RefreshCw
                  size={15}
                  className={modelsRefreshing ? styles.spin : undefined}
                  aria-hidden="true"
                />
                <span>{t('plugins.accounts.refreshModels')}</span>
              </button>
              {provider.usage && providerAccounts.length > 0 ? (
                <button
                  type="button"
                  className={styles.actionButton}
                  disabled={usageBusy}
                  onClick={() => void refreshUsage(undefined, false, true)}
                >
                  <Gauge size={15} aria-hidden="true" />
                  <span>{t('plugins.accounts.refreshUsageAll')}</span>
                </button>
              ) : null}
              {provider.checkin && providerAccounts.length > 0 ? (
                <button
                  type="button"
                  className={styles.actionButton}
                  disabled={checkinBusy}
                  onClick={() => void runCheckin()}
                >
                  <CalendarCheck size={15} aria-hidden="true" />
                  <span>{t('plugins.accounts.checkinAll')}</span>
                </button>
              ) : null}
              {providerMenuActions.length > 0 && onTriggerAction ? (
                <Dropdown
                  trigger={['click']}
                  menu={{
                    items: providerMenuActions.map((action) => ({
                      key: `${action.pluginId}:${action.pageId}:${action.id}`,
                      label: getPluginPageTitle(
                        {
                          title: action.title || action.pluginName,
                          titles: action.titles ?? {},
                        },
                        i18n.language,
                      ),
                    })),
                    onClick: ({ key }) => {
                      const action = providerMenuActions.find(
                        (entry) => `${entry.pluginId}:${entry.pageId}:${entry.id}` === key,
                      );
                      if (!action) {
                        return;
                      }
                      onTriggerAction(action, {
                        id: provider.id,
                        name: provider.name || provider.id,
                      });
                    },
                  }}
                >
                  <button type="button" className={styles.actionButton}>
                    <Puzzle size={15} aria-hidden="true" />
                    <span>{t('plugins.accounts.pluginActions')}</span>
                    <ChevronDown size={13} aria-hidden="true" />
                  </button>
                </Dropdown>
              ) : null}
              {provider.checkin ? (
                <Tooltip title={t('plugins.accounts.autoCheckinHint')}>
                  <label
                    className={`${styles.autoCheckinControl} ${
                      providerAutoCheckinBusy ? styles.switchControlDisabled : ''
                    }`}
                  >
                    <span className={styles.switchLabel}>
                      {t('plugins.accounts.autoCheckin')}
                    </span>
                    <Switch
                      size="small"
                      checked={Boolean(provider.autoCheckin)}
                      loading={providerAutoCheckinBusy}
                      disabled={providerAutoCheckinBusy}
                      aria-label={t('plugins.accounts.autoCheckin')}
                      onChange={(checked) => void handleProviderAutoCheckinToggle(checked)}
                    />
                  </label>
                </Tooltip>
              ) : null}
            </div>
            {provider.checkin && provider.autoCheckin && autoCheckinScheduleText ? (
              <div className={styles.autoCheckinScheduleRow}>
                {onOpenCheckinOrchestration ? (
                  <Tooltip title={t('plugins.checkin.drawerOpen')}>
                    <button
                      type="button"
                      className={styles.autoCheckinScheduleLink}
                      onClick={() => onOpenCheckinOrchestration(provider.id)}
                    >
                      <Clock size={12} aria-hidden="true" />
                      <span>{autoCheckinScheduleText}</span>
                    </button>
                  </Tooltip>
                ) : (
                  <span className={styles.autoCheckinScheduleText}>
                    <Clock size={12} aria-hidden="true" />
                    <span>{autoCheckinScheduleText}</span>
                  </span>
                )}
              </div>
            ) : null}
          </div>

          <div className={styles.providerTagsRow}>
            <span className={styles.providerTagsLabel}>
              <TagIcon size={13} aria-hidden="true" />
              <span>{t('plugins.accounts.tags.label')}</span>
            </span>
            <ChannelTagsInput
              className={styles.providerTagsInput}
              value={providerTags}
              onChange={(next) => void handleProviderTagsChange(next)}
              suggestions={allTags}
              placeholder={t('plugins.accounts.tags.placeholder')}
              ariaLabel={t('plugins.accounts.tags.label')}
              disabled={providerTagsBusy}
              loading={providerTagsBusy}
            />
          </div>

          <div className={styles.providerTagsRow}>
            <span className={styles.providerTagsLabel}>
              <Network size={13} aria-hidden="true" />
              <span>{t('plugins.accounts.proxy.channelLabel')}</span>
            </span>
            <div className={styles.providerTagsInput}>
              <ChannelProxySelect
                context="plugin-channel"
                value={provider.proxy ?? null}
                onChange={(nextProxy) => void handleProviderProxyChange(nextProxy)}
                disabled={providerProxyBusy}
                profiles={proxyProfiles}
                profilesLoading={proxyProfilesLoading}
                profilesLoadFailed={proxyProfilesLoadFailed}
              />
            </div>
          </div>

          <div className={styles.providerTagsRow}>
            <span className={styles.providerTagsLabel}>
              <Gauge size={13} aria-hidden="true" />
              <span>{t('plugins.accounts.rateLimit.label')}</span>
            </span>
            <div className={styles.rateLimitRowBody}>
              {providerRateLimitChips.length > 0 ? (
                <div className={styles.rateLimitChipRow}>
                  {providerRateLimitChips.map((chip) => (
                    <span
                      key={chip.key}
                      className={`${styles.rateLimitChip} ${
                        chip.exhausted
                          ? styles.rateLimitChipExhausted
                          : chip.warning
                            ? styles.rateLimitChipWarning
                            : ''
                      }`}
                    >
                      {chip.text}
                    </span>
                  ))}
                </div>
              ) : (
                <span className={styles.rateLimitUnconfigured}>
                  {t('plugins.accounts.rateLimit.unconfigured')}
                </span>
              )}
              {onOpenRateLimit ? (
                <AppButton
                  size="sm"
                  variant="subtle"
                  icon={<Gauge size={13} aria-hidden="true" />}
                  onClick={() => onOpenRateLimit(provider)}
                >
                  {t('plugins.accounts.rateLimit.configure')}
                </AppButton>
              ) : null}
            </div>
          </div>

          <section className={styles.section}>
            <div className={styles.sectionHeader}>
              <h3>{t('plugins.accounts.accountsTitle')}</h3>
              <span className={styles.sectionHint}>
                {t('plugins.accounts.accountsHint')}
              </span>
              {canReorderAccounts ? (
                <div className={styles.accountStrategyControl}>
                  <span>{t('plugins.accounts.accountStrategy')}</span>
                  <Select<ChannelScheduleStrategy>
                    className={styles.accountStrategySelect}
                    value={accountStrategy}
                    options={accountStrategyOptions}
                    loading={accountStrategyBusy}
                    disabled={accountStrategyBusy}
                    aria-label={t('plugins.accounts.accountStrategy')}
                    onChange={(value) => void handleAccountStrategyChange(value)}
                  />
                </div>
              ) : null}
            </div>
            {canReorderAccounts ? (
              <p className={styles.sectionHint}>
                {t('plugins.accounts.reorderHint')}
              </p>
            ) : null}

            {providerAccounts.length === 0 ? (
              <div className={styles.inlineEmpty}>
                <span>{t('plugins.accounts.noAccountsDesc')}</span>
                <button
                  type="button"
                  className={styles.textButton}
                  onClick={() => setLoginProvider(provider)}
                >
                  <LogIn size={14} aria-hidden="true" />
                  <span>{t('plugins.accounts.login')}</span>
                </button>
              </div>
            ) : (
              <DndContext
                sensors={accountSensors}
                collisionDetection={closestCenter}
                modifiers={[restrictToVerticalAxis]}
                onDragEnd={(event) => void handleAccountDragEnd(event)}
              >
                <SortableContext
                  items={providerAccounts.map((account) => account.account)}
                  strategy={verticalListSortingStrategy}
                >
                  <div className={styles.accountList} ref={accountListRef}>
                    {providerAccounts.map((account) => {
                  const label = account.displayName || account.account;
                  const usage = usageByAccount[account.account];
                  const usageError = usageErrors[account.account];
                  const quotaRows = quotaRowsByAccount[account.account] ?? [];
                  const checkinResult = checkinResults[account.account];
                  const providerAccount = provider.accounts.find(
                    (entry) => entry.key === account.account,
                  );
                  const planLabel = usage?.plan || providerAccount?.plan || '';
                  const cardActions = usage?.actions ?? [];
                  const expiresAtTimestamp = account.expiresAt ? account.expiresAt : Number.NaN;
                  const expiry = Number.isFinite(expiresAtTimestamp)
                    && !Number.isNaN(new Date(expiresAtTimestamp).getTime())
                    ? new Date(expiresAtTimestamp).toISOString()
                    : '';
                  const expired = Boolean(expiry) && expiresAtTimestamp < Date.now();
                  const showCredentialExpiry = expired || isMeaningfulExpiryDate(expiry);
                  const planUntil = isMeaningfulExpiryDate(usage?.until)
                    ? formatDateTime(usage.until, i18n.language)
                    : '';
                  const accountBusy = accountBusyKey === account.account;
                  const accountProxySelection = account.proxy ?? null;
                  const hasAccountProxyOverride = Boolean(
                    accountProxySelection && accountProxySelection.mode !== 'inherit',
                  );
                  const accountProxyBadge = hasAccountProxyOverride
                    ? formatProxySelectionBadge(
                      accountProxySelection,
                      proxyProfiles,
                      accountProxyBadgeLabels,
                    )
                    : '';
                  const accountProxyOpen = accountProxyOpenKey === account.account;
                  const accountProxyBusy = accountProxyBusyKey === account.account;
                  const lastCheckinTime = account.lastCheckinAt
                    ? formatDateTime(account.lastCheckinAt, i18n.language)
                    : '';
                  const primaryIdentity = usage?.user || label;
                  const showAccountKey = providerAccounts.length > 1
                    && account.account !== primaryIdentity;
                  const hasFootnotes = Boolean(
                    planUntil
                    || usage?.signIn === 'expired'
                    || showCredentialExpiry
                    || account.lastCheckinOutcome
                    || account.lastCheckinAt,
                  );

                  return (
                    <SortableAccountShell
                      key={account.account}
                      accountKey={account.account}
                      disabled={!canReorderAccounts || reorderingAccounts}
                      dragHandleLabel={t('plugins.accounts.reorderHandle', {
                        account: label,
                      })}
                    >
                      {(dragHandle) => (
                        <article className={styles.accountCard}>
                          <div className={styles.accountTop}>
                            {dragHandle}
                            <span
                              className={`${styles.accountStatus} ${
                                account.enabled ? styles.accountStatusOn : ''
                              }`}
                              aria-hidden="true"
                            >
                          {account.enabled ? (
                            <CheckCircle2 size={18} />
                          ) : (
                            <Circle size={18} />
                          )}
                        </span>
                        <div className={styles.accountIdentity}>
                          <div className={styles.accountHeadline}>
                            <span className={styles.accountName} title={label}>
                              {primaryIdentity}
                            </span>
                            {planLabel ? (
                              <span className={styles.planPill}>{planLabel}</span>
                            ) : null}
                            <span className={styles.accountType}>
                              {account.authType === 'oauth'
                                ? t('plugins.accounts.accountTypeOauth')
                                : t('plugins.accounts.accountTypeApi')}
                            </span>
                            {showAccountKey ? (
                              <span className={styles.accountKey} title={account.account}>
                                {account.account}
                              </span>
                            ) : null}
                          </div>
                        </div>
                        {provider.usage ? (
                          <Tooltip title={t('plugins.accounts.refreshUsage')}>
                            <button
                              type="button"
                              className={styles.inlineIconButton}
                              aria-label={t('plugins.accounts.refreshUsage')}
                              disabled={usageBusy}
                              onClick={() => void refreshUsage([account.account], true, true)}
                            >
                              <RefreshCw size={13} aria-hidden="true" />
                            </button>
                          </Tooltip>
                        ) : null}
                        <div className={styles.accountControls}>
                          <Tooltip title={t('plugins.accounts.enabledHint')}>
                            <label
                              className={`${styles.switchControl} ${
                                accountBusy ? styles.switchControlDisabled : ''
                              }`}
                            >
                              <span className={styles.switchLabel}>
                                {t('plugins.accounts.enabledLabel')}
                              </span>
                              <Switch
                                size="small"
                                checked={account.enabled}
                                loading={accountBusy}
                                disabled={accountBusy}
                                aria-label={t('plugins.accounts.enabledToggle')}
                                onChange={(checked) =>
                                  void handleAccountToggle(account, checked)}
                              />
                            </label>
                          </Tooltip>
                          <span className={styles.controlsDivider} aria-hidden="true" />
                          <div className={styles.iconActions}>
                            <Popover
                              trigger="click"
                              placement="bottomRight"
                              arrow={false}
                              open={accountProxyOpen}
                              onOpenChange={(nextOpen) => {
                                setAccountProxyOpenKey((current) => {
                                  if (nextOpen) {
                                    return account.account;
                                  }
                                  return current === account.account ? null : current;
                                });
                              }}
                              content={(
                                <div className={styles.accountProxyPopover}>
                                  <span className={styles.accountProxyPopoverTitle}>
                                    {t('plugins.accounts.proxy.accountPopoverTitle')}
                                  </span>
                                  <ChannelProxySelect
                                    context="plugin-account"
                                    value={accountProxySelection}
                                    onChange={(nextProxy) =>
                                      void handleAccountProxyChange(account, nextProxy)}
                                    disabled={Boolean(accountProxyBusyKey)}
                                    profiles={proxyProfiles}
                                    profilesLoading={proxyProfilesLoading}
                                    profilesLoadFailed={proxyProfilesLoadFailed}
                                  />
                                  <span className={styles.accountProxyPopoverHint}>
                                    {t('plugins.accounts.proxy.accountPopoverHint')}
                                  </span>
                                </div>
                              )}
                            >
                              <button
                                type="button"
                                className={`${styles.accountProxyButton} ${
                                  hasAccountProxyOverride
                                    ? styles.accountProxyButtonActive
                                    : ''
                                }`}
                                aria-label={t('plugins.accounts.proxy.accountButtonAria')}
                                aria-pressed={hasAccountProxyOverride}
                                title={hasAccountProxyOverride
                                  ? accountProxyBadge
                                  : t('plugins.accounts.proxy.accountButtonAria')}
                              >
                                {accountProxyBusy ? (
                                  <Loader2
                                    size={13}
                                    className={styles.spin}
                                    aria-hidden="true"
                                  />
                                ) : (
                                  <Network size={13} aria-hidden="true" />
                                )}
                                {accountProxyBadge ? (
                                  <span className={styles.accountProxyBadge}>
                                    {accountProxyBadge}
                                  </span>
                                ) : null}
                              </button>
                            </Popover>
                            <Tooltip title={t('plugins.accounts.check')}>
                              <button
                                type="button"
                                className={styles.iconButton}
                                aria-label={t('plugins.accounts.check')}
                                disabled={checkBusyAccount === account.account}
                                onClick={() => void handleCheck(account)}
                              >
                                {checkBusyAccount === account.account ? (
                                  <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                                ) : (
                                  <PlugZap size={14} aria-hidden="true" />
                                )}
                              </button>
                            </Tooltip>
                            {provider.checkin ? (
                              <Tooltip title={t('plugins.accounts.checkin')}>
                                <button
                                  type="button"
                                  className={styles.iconButton}
                                  aria-label={t('plugins.accounts.checkin')}
                                  disabled={checkinBusy}
                                  onClick={() => void runCheckin([account.account])}
                                >
                                  <CalendarCheck size={14} aria-hidden="true" />
                                </button>
                              </Tooltip>
                            ) : null}
                            <Tooltip title={t('plugins.accounts.signOut')}>
                              <button
                                type="button"
                                className={`${styles.iconButton} ${styles.iconButtonDanger}`}
                                aria-label={t('plugins.accounts.signOut')}
                                onClick={() => handleSignOut(account)}
                              >
                                <LogOut size={14} aria-hidden="true" />
                              </button>
                            </Tooltip>
                          </div>
                        </div>
                      </div>

                      <div className={styles.quotaArea}>
                        {usage ? (
                          <>
                            {usage.error ? (
                              <div className={styles.inlineError}>
                                {t('plugins.accounts.usageError', { error: usage.error })}
                              </div>
                            ) : null}
                            {usage.balance || quotaRows.length > 0 ? (
                              <div className={styles.quotaStrip} data-quota-strip="true">
                                {usage.balance ? (
                                  <span className={styles.walletInline}>
                                    {t('plugins.accounts.walletBalance', {
                                      balance: usage.balance,
                                    })}
                                  </span>
                                ) : null}
                                {quotaRows.map((row) => {
                                  const resetText = row.resetAt
                                    ? t('plugins.accounts.resetIn', {
                                      time: formatCountdown(row.resetAt),
                                    })
                                    : '';
                                  const runsOutText = row.runsOutAt
                                    ? t('plugins.accounts.runsOutIn', {
                                      time: formatCountdown(row.runsOutAt),
                                    })
                                    : '';
                                  const valueText = row.percentText
                                    ? `${row.amountText ? `${row.amountText} · ` : ''}${
                                      t('plugins.accounts.usedPercent', {
                                        percent: row.percentText,
                                      })
                                    }`
                                    : row.amountText || row.balanceText || '';
                                  return (
                                    <div
                                      key={row.key}
                                      className={styles.quotaItem}
                                      data-quota-item="true"
                                    >
                                      <span className={styles.quotaName}>
                                        {row.name || t('plugins.accounts.quotaWindow')}
                                        {row.credits ? (
                                          <span className={styles.creditsTag}>
                                            {t('plugins.accounts.creditsTag')}
                                          </span>
                                        ) : null}
                                        {row.aside ? (
                                          <span className={styles.asideTag}>
                                            {t('plugins.accounts.asideTag')}
                                          </span>
                                        ) : null}
                                      </span>
                                      {row.percent != null ? (
                                        <span
                                          className={styles.quotaTrack}
                                          style={{ position: 'relative' }}
                                          aria-hidden="true"
                                        >
                                          <span
                                            className={`${styles.quotaFill} ${
                                              row.level === 'error'
                                                ? styles.quotaFillError
                                                : row.level === 'warning'
                                                  ? styles.quotaFillWarning
                                                  : ''
                                            }`}
                                            style={{ width: `${Math.min(100, row.percent)}%` }}
                                          />
                                          {row.marker != null ? (
                                            <span
                                              data-quota-marker="true"
                                              style={{
                                                position: 'absolute',
                                                top: 0,
                                                bottom: 0,
                                                left: `${row.marker}%`,
                                                width: 2,
                                                marginLeft: -1,
                                                background: 'currentColor',
                                                opacity: 0.65,
                                              }}
                                            />
                                          ) : null}
                                        </span>
                                      ) : null}
                                      {valueText ? (
                                        <span className={styles.quotaValue}>{valueText}</span>
                                      ) : null}
                                      {row.displayText ? (
                                        <span
                                          className={styles.quotaDisplay}
                                          title={row.displayText}
                                        >
                                          {row.displayText}
                                        </span>
                                      ) : null}
                                      {resetText || runsOutText ? (
                                        <span className={styles.quotaReset}>
                                          {resetText}
                                          {runsOutText}
                                        </span>
                                      ) : null}
                                    </div>
                                  );
                                })}
                              </div>
                            ) : (
                              <div className={styles.usageEmpty}>
                                {t('plugins.accounts.usageEmpty')}
                              </div>
                            )}
                          </>
                        ) : usageLoadingAccounts[account.account] ? (
                          <div className={styles.usageEmpty}>
                            <Spin size="small" />
                            <span>{t('common.loading')}</span>
                          </div>
                        ) : (
                          <div className={styles.usageEmpty}>
                            {usageError
                              ? t('plugins.accounts.usageLoadFailed', { error: usageError })
                              : t('plugins.accounts.usageEmpty')}
                          </div>
                        )}
                        {usage && usageError ? (
                          <Tooltip title={usageError}>
                            <span className={styles.usageRefreshWarning}>
                              <CircleAlert size={12} aria-hidden="true" />
                              <span>{t('plugins.accounts.usageRefreshFailedCached')}</span>
                            </span>
                          </Tooltip>
                        ) : null}
                        {hasFootnotes ? (
                          <div className={styles.accountFootnotes}>
                            {planUntil ? (
                              <span>
                                {t('plugins.accounts.usageUntil', { time: planUntil })}
                              </span>
                            ) : null}
                            {usage?.signIn === 'expired' ? (
                              <span className={styles.usageWarning}>
                                {t('plugins.accounts.signInExpired')}
                              </span>
                            ) : null}
                            {showCredentialExpiry ? (
                              <span className={expired ? styles.expiryExpired : undefined}>
                                {expired
                                  ? t('plugins.accounts.expired')
                                  : t('plugins.accounts.expiresAt', {
                                    time: formatDateTime(expiry, i18n.language),
                                  })}
                              </span>
                            ) : null}
                            {account.lastCheckinOutcome || account.lastCheckinAt ? (
                              <span
                                className={styles.accountCheckinMeta}
                                title={account.lastCheckinMessage ?? undefined}
                              >
                                {lastCheckinTime
                                  ? t('plugins.accounts.lastCheckin', {
                                    outcome: checkinOutcomeLabel(account.lastCheckinOutcome),
                                    time: lastCheckinTime,
                                  })
                                  : t('plugins.accounts.lastCheckinNoTime', {
                                    outcome: checkinOutcomeLabel(account.lastCheckinOutcome),
                                  })}
                              </span>
                            ) : null}
                            {account.lastCheckinOutcome === 'action_required' ? (
                              <span className={styles.usageWarning}>
                                {t('plugins.accounts.checkinActionRequired')}
                                {account.lastCheckinMessage
                                  ? ` · ${account.lastCheckinMessage}`
                                  : ''}
                              </span>
                            ) : null}
                          </div>
                        ) : null}
                        {checkinResult ? (
                          <div
                            className={`${styles.checkinStatus} ${checkinStatusClass(checkinResult)}`}
                          >
                            <CalendarCheck size={12} aria-hidden="true" />
                            <span>
                              {t('plugins.accounts.checkinStatusLabel')}
                              {': '}
                              {checkinStatusText(checkinResult)}
                              {checkinResult.message ? ` · ${checkinResult.message}` : ''}
                            </span>
                          </div>
                        ) : null}
                        {cardActions.length > 0 ? (
                          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, marginTop: 8 }}>
                            {cardActions.map((action) => {
                              const actionLabel = pickLocalizedText(
                                action.labels,
                                action.label,
                                i18n.language,
                              );
                              const actionBusy = cardActionBusyKey === `${account.account}:${action.id}`;
                              return (
                                <button
                                  key={action.id}
                                  type="button"
                                  className={styles.textButton}
                                  disabled={Boolean(cardActionBusyKey)}
                                  onClick={() => void runCardAction(account, action)}
                                >
                                  {actionBusy ? (
                                    <Loader2 size={13} className={styles.spin} aria-hidden="true" />
                                  ) : (
                                    <Play size={13} aria-hidden="true" />
                                  )}
                                  <span>{actionLabel}</span>
                                </button>
                              );
                            })}
                          </div>
                        ) : null}
                        </div>
                        </article>
                      )}
                    </SortableAccountShell>
                  );
                })}
                  </div>
                </SortableContext>
              </DndContext>
            )}
          </section>

          <section className={styles.section}>
            <div className={styles.sectionHeader}>
              <h3>{t('plugins.accounts.modelsTitle')}</h3>
              <span className={styles.sectionHint}>
                {t('plugins.accounts.modelsCount', {
                  count: provider.models.length,
                })}
              </span>
              <Input
                allowClear
                value={modelSearch}
                onChange={(event) => setModelSearch(event.target.value)}
                prefix={<Search size={14} aria-hidden="true" />}
                placeholder={t('plugins.accounts.modelSearch')}
                className={styles.modelSearch}
              />
            </div>
            {provider.models.length === 0 ? (
              <div className={styles.inlineEmpty}>
                {t('plugins.accounts.modelsEmpty')}
              </div>
            ) : filteredModels.length === 0 ? (
              <div className={styles.inlineEmpty}>
                {t('plugins.accounts.modelsFilteredEmpty')}
              </div>
            ) : (
              <div className={styles.modelWall}>
                {filteredModels.map((model) => {
                  const contextWindow = model.maxContext && model.maxContext > 0
                    ? model.maxContext
                    : model.context;
                  const modelTag = model.tag?.trim() ?? '';
                  const capabilityLabels = [
                    model.reasoning ? t('plugins.accounts.modelFlags.reasoning') : '',
                    model.image ? t('plugins.accounts.modelFlags.vision') : '',
                    model.fast ? t('plugins.accounts.modelFlags.fast') : '',
                  ].filter(Boolean);
                  // Gateway takeover and Coding CLI sync only carry chat
                  // models; anything that declares outputs without text is
                  // flagged rather than silently dropped.
                  const nonChatModel = Boolean(model.outputsSaid)
                    && !(model.outputs ?? []).some(
                      (output) => output.toLowerCase() === 'text',
                    );
                  return (
                    <Tooltip
                      key={model.id}
                      title={(
                        <div className={styles.modelTooltip}>
                          <span className={styles.modelTooltipId}>{model.id}</span>
                          {model.name && model.name !== model.id ? (
                            <span>{model.name}</span>
                          ) : null}
                          <span>
                            {t('plugins.accounts.modelTooltipProtocol', {
                              protocol: getProtocolLabel(model.npm),
                            })}
                          </span>
                          <span>
                            {t('plugins.accounts.modelTooltipContext', {
                              context: formatContextWindow(contextWindow),
                            })}
                          </span>
                          <span>
                            {capabilityLabels.length > 0
                              ? t('plugins.accounts.modelTooltipCapabilities', {
                                capabilities: capabilityLabels.join(
                                  i18n.language.startsWith('zh') ? '、' : ', ',
                                ),
                              })
                              : t('plugins.accounts.modelTooltipNone')}
                          </span>
                          {nonChatModel ? (
                            <span className={styles.modelTooltipHint}>
                              {t('plugins.accounts.nonChatHint')}
                            </span>
                          ) : null}
                          <span className={styles.modelTooltipHint}>
                            {t('plugins.accounts.modelIdCopyHint')}
                          </span>
                        </div>
                      )}
                    >
                      <button
                        type="button"
                        className={styles.modelPill}
                        onClick={() => void copyModelId(model.id)}
                      >
                        <span className={styles.modelPillName}>
                          {model.name || model.id}
                        </span>
                        {nonChatModel ? (
                          <span className={styles.modelBadge}>
                            {t('plugins.accounts.nonChatTag')}
                          </span>
                        ) : null}
                        {model.reasoning ? (
                          <span
                            className={styles.modelCapability}
                            aria-label={t('plugins.accounts.modelFlags.reasoning')}
                          >
                            <Brain size={12} aria-hidden="true" />
                          </span>
                        ) : null}
                        {model.image ? (
                          <span
                            className={styles.modelCapability}
                            aria-label={t('plugins.accounts.modelFlags.vision')}
                          >
                            <Eye size={12} aria-hidden="true" />
                          </span>
                        ) : null}
                        {model.fast ? (
                          <span
                            className={styles.modelCapability}
                            aria-label={t('plugins.accounts.modelFlags.fast')}
                          >
                            <Zap size={12} aria-hidden="true" />
                          </span>
                        ) : null}
                        {model.free ? (
                          <span className={styles.modelBadgeFree}>
                            {t('plugins.accounts.modelFlags.free')}
                          </span>
                        ) : model.rate > 0 ? (
                          <span className={styles.modelBadge}>{model.rate}×</span>
                        ) : null}
                        {modelTag ? (
                          <span className={styles.modelBadge}>{modelTag}</span>
                        ) : null}
                        {contextWindow > 0 ? (
                          <span className={styles.modelBadge}>
                            {formatContextWindow(contextWindow)}
                          </span>
                        ) : null}
                      </button>
                    </Tooltip>
                  );
                })}
              </div>
            )}
          </section>

          {provider.options.length > 0 ? (
            <section className={styles.section}>
              <div className={styles.sectionHeader}>
                <h3>{t('plugins.accounts.optionsTitle')}</h3>
                <span className={styles.sectionHint}>
                  {t('plugins.accounts.optionsHint')}
                </span>
              </div>
              <div className={styles.optionList}>
                {provider.options.map((option) => {
                  const label = pickLocalizedText(option.labels, option.label, i18n.language);
                  const description = pickLocalizedText(
                    option.descriptions,
                    option.description,
                    i18n.language,
                  );
                  const checked = providerOptionValues[provider.id]?.[option.key]
                    ?? option.default;
                  return (
                    <div key={option.key} className={styles.optionRow}>
                      <div className={styles.optionBody}>
                        <span className={styles.optionLabel}>{label}</span>
                        {description ? (
                          <span className={styles.optionDesc}>{description}</span>
                        ) : null}
                      </div>
                      <Switch
                        size="small"
                        checked={checked}
                        aria-label={label}
                        onChange={(nextChecked) =>
                          handleProviderOptionToggle(option, nextChecked)}
                      />
                    </div>
                  );
                })}
              </div>
            </section>
          ) : null}

          <PluginPanelSlot
            slot="provider"
            panels={panels ?? []}
            active={open}
            theme={bridgeTheme}
            contextExtra={panelContextExtra}
            installedPlugins={installedPlugins}
            onOptionsChanged={onPanelOptionsChanged}
            onOpenInstall={onOpenInstall}
          />
        </div>
      ) : null}

      <PluginLoginModal
        open={Boolean(loginProvider)}
        provider={loginProvider}
        onClose={() => setLoginProvider(null)}
        onSignedIn={() => {
          setLoginProvider(null);
          if (onAccountSignedIn) {
            onAccountSignedIn();
          } else {
            void onAccountsChanged();
            void onDataChanged();
          }
        }}
        proxyProfiles={proxyProfiles}
        proxyProfilesLoading={proxyProfilesLoading}
        proxyProfilesLoadFailed={proxyProfilesLoadFailed}
      />
      <AddPluginToCliModal
        open={addToCliOpen}
        provider={provider}
        accounts={providerAccounts}
        onClose={() => setAddToCliOpen(false)}
      />
    </Drawer>
  );
};

export default PluginProviderDetailDrawer;
