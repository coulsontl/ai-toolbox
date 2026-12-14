import React from 'react';
import {
  App,
  Dropdown,
  Input,
  Spin,
  Switch,
  Tooltip,
  type MenuProps,
} from 'antd';
import {
  BarChart3,
  Copy,
  Eye,
  Globe,
  KeyRound,
  MoreHorizontal,
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Shield,
  Trash2,
  TriangleAlert,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import {
  deletePluginApiKey,
  listCustomChannels,
  listPluginApiKeys,
  revealPluginApiKey,
  rotatePluginApiKey,
  setPluginApiKeyAuthEnabled,
  setPluginApiKeyEnabled,
  setPluginApiKeyNetworkAccess,
  type CustomChannelView,
  type PluginApiKeyListResponse,
  type PluginApiKeyView,
  type PluginProviderRow,
} from '@/services';
import { copyTextToClipboard } from '@/services/clipboardApi';
import {
  filterApiKeys,
  formatCompactTokenCount,
  formatUsdCost,
  resolveApiKeyChannelLabels,
  resolveApiKeyLastUsedText,
  type ApiKeyStatusFilter,
} from '../utils/apiKeyHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import { loadPluginProvidersShared } from '../utils/providerCache';
import ApiKeyEditorModal, { type ApiKeyChannelOption } from './ApiKeyEditorModal';
import ApiKeyNetworkAllowlistModal from './ApiKeyNetworkAllowlistModal';
import ApiKeyRevealModal from './ApiKeyRevealModal';
import ApiKeyUsageModal from './ApiKeyUsageModal';
import styles from './PluginApiKeysView.module.less';

interface PluginApiKeysViewProps {
  /** The API keys tab is the active, visible management stage. */
  active: boolean;
  /** Parent refresh counter; a change re-reads keys and channels. */
  refreshKey: number;
  /** Only query the Bun host for channel lists when a provider plugin is enabled. */
  hasProviderPlugins: boolean;
  /** Sidebar badge = total number of keys (no search/filter applied). */
  onApiKeysCountChange: (count: number) => void;
}

interface RevealState {
  secretKey: string;
  name: string;
  mode: 'view' | 'created' | 'rotated';
}

const SEARCH_DEBOUNCE_MS = 150;

const PluginApiKeysView: React.FC<PluginApiKeysViewProps> = ({
  active,
  refreshKey,
  hasProviderPlugins,
  onApiKeysCountChange,
}) => {
  const { t, i18n } = useTranslation();
  const { message, modal } = App.useApp();

  const [authEnabled, setAuthEnabled] = React.useState(false);
  const [items, setItems] = React.useState<PluginApiKeyView[]>([]);
  const [allowRemote, setAllowRemote] = React.useState(false);
  const [allowedIps, setAllowedIps] = React.useState<string[]>([]);
  const [gatewayRunning, setGatewayRunning] = React.useState(false);
  const [gatewayListenHost, setGatewayListenHost] = React.useState('127.0.0.1');
  const [gatewayListenPort, setGatewayListenPort] = React.useState(0);
  const [lanAddresses, setLanAddresses] = React.useState<string[]>([]);
  const [networkBusy, setNetworkBusy] = React.useState(false);
  const [allowlistOpen, setAllowlistOpen] = React.useState(false);
  const [channelOptions, setChannelOptions] = React.useState<ApiKeyChannelOption[]>([]);
  const [loading, setLoading] = React.useState(true);
  const [refreshing, setRefreshing] = React.useState(false);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [channelsLoadError, setChannelsLoadError] = React.useState<string | null>(null);
  const [channelsReloading, setChannelsReloading] = React.useState(false);
  const [authBusy, setAuthBusy] = React.useState(false);
  const [togglingId, setTogglingId] = React.useState<string | null>(null);
  const [secretBusyId, setSecretBusyId] = React.useState<string | null>(null);
  const [searchInput, setSearchInput] = React.useState('');
  const [search, setSearch] = React.useState('');
  const [statusFilter, setStatusFilter] = React.useState<ApiKeyStatusFilter>('all');
  const [editorOpen, setEditorOpen] = React.useState(false);
  const [editorTarget, setEditorTarget] = React.useState<PluginApiKeyView | null>(null);
  const [usageTarget, setUsageTarget] = React.useState<PluginApiKeyView | null>(null);
  const [revealState, setRevealState] = React.useState<RevealState | null>(null);

  const keysRequestSeqRef = React.useRef(0);
  const channelsRequestSeqRef = React.useRef(0);
  const loadSeqRef = React.useRef(0);

  React.useEffect(() => {
    const timer = window.setTimeout(() => setSearch(searchInput.trim()), SEARCH_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [searchInput]);

  // One source of truth for the sidebar badge: every reload and local
  // mutation lands in `items`.
  React.useEffect(() => {
    if (loading && items.length === 0) {
      return;
    }
    onApiKeysCountChange(items.length);
  }, [items.length, loading, onApiKeysCountChange]);

  const channelNameById = React.useMemo(
    () => new Map(channelOptions.map((channel) => [channel.id, channel.name])),
    [channelOptions],
  );

  /** Fold one `plugins_list_api_keys` response into every piece of state. */
  const applyListResponse = React.useCallback((response: PluginApiKeyListResponse) => {
    setAuthEnabled(response.authEnabled);
    setItems(response.items);
    setAllowRemote(response.allowRemote);
    setAllowedIps(response.allowedIps);
    setGatewayRunning(response.gatewayRunning);
    setGatewayListenHost(response.gatewayListenHost);
    setGatewayListenPort(response.gatewayListenPort);
    setLanAddresses(response.lanAddresses);
  }, []);

  /**
   * The provider load runs after the keys have rendered. This ref remembers
   * the text the provider failure put on screen so a later provider success
   * only clears its own error, never a custom-channel one.
   */
  const providerChannelsErrorRef = React.useRef<string | null>(null);

  const buildCustomChannelOptions = React.useCallback(
    (channels: CustomChannelView[]): ApiKeyChannelOption[] =>
      channels.map((channel) => ({
        id: channel.id,
        name: channel.name || channel.id,
        source: 'custom' as const,
        enabled: channel.enabled,
        tags: channel.tags ?? [],
      })),
    [],
  );

  /** Rebuild the option list from the shared provider cache, keeping customs. */
  const mergeProviderChannelOptions = React.useCallback((providerRows: PluginProviderRow[]) => {
    setChannelOptions((current) => [
      ...providerRows.map((provider) => ({
        id: provider.id,
        name: provider.name || provider.id,
        source: 'plugin' as const,
        enabled: true,
        tags: provider.tags ?? [],
      })),
      ...current.filter((option) => option.source === 'custom'),
    ]);
  }, []);

  /**
   * Replace the custom part of the option list. While provider plugins exist,
   * plugin options already loaded from the shared cache stay until the
   * background provider load refreshes them, so editing a key on a cold cache
   * never shows its channels as missing for the duration of that load. With
   * no provider plugins, stale plugin options are dropped instead.
   */
  const applyCustomChannels = React.useCallback((channels: CustomChannelView[]) => {
    setChannelOptions((current) => [
      ...(hasProviderPlugins
        ? current.filter((option) => option.source === 'plugin')
        : []),
      ...buildCustomChannelOptions(channels),
    ]);
    if (!hasProviderPlugins || !providerChannelsErrorRef.current) {
      providerChannelsErrorRef.current = null;
      setChannelsLoadError(null);
    }
  }, [buildCustomChannelOptions, hasProviderPlugins]);

  /**
   * Load provider channels in the background. Returns the provider error
   * text, or `null` on success (or when a newer channels request owns the UI).
   */
  const loadProviderChannels = React.useCallback(
    async (channelsSeq: number): Promise<string | null> => {
      try {
        const providerRows = await loadPluginProvidersShared();
        if (channelsSeq === channelsRequestSeqRef.current) {
          mergeProviderChannelOptions(providerRows);
          const providerError = providerChannelsErrorRef.current;
          if (providerError) {
            providerChannelsErrorRef.current = null;
            setChannelsLoadError((current) => (current === providerError ? null : current));
          }
        }
        return null;
      } catch (error) {
        if (channelsSeq !== channelsRequestSeqRef.current) {
          return null;
        }
        const providerError = formatPluginError(error);
        providerChannelsErrorRef.current = providerError;
        setChannelsLoadError(providerError);
        return providerError;
      }
    },
    [mergeProviderChannelOptions],
  );

  const loadAll = React.useCallback(async (manual: boolean) => {
    const loadSeq = loadSeqRef.current + 1;
    loadSeqRef.current = loadSeq;
    if (manual) {
      setRefreshing(true);
    } else {
      setLoading(true);
    }
    const keysSeq = keysRequestSeqRef.current + 1;
    keysRequestSeqRef.current = keysSeq;
    const channelsSeq = channelsRequestSeqRef.current + 1;
    channelsRequestSeqRef.current = channelsSeq;

    try {
      const [keysResult, customResult] = await Promise.allSettled([
        listPluginApiKeys(),
        listCustomChannels(),
      ]);

      let keysError: string | null = null;
      if (keysSeq === keysRequestSeqRef.current) {
        if (keysResult.status === 'fulfilled') {
          applyListResponse(keysResult.value);
          setLoadError(null);
        } else {
          keysError = formatPluginError(keysResult.reason);
          setLoadError(keysError);
        }
      }

      let customError: string | null = null;
      if (channelsSeq === channelsRequestSeqRef.current) {
        if (customResult.status === 'fulfilled') {
          applyCustomChannels(customResult.value);
        } else {
          customError = formatPluginError(customResult.reason);
          providerChannelsErrorRef.current = null;
          setChannelsLoadError(customError);
        }
      }

      if (manual && keysSeq === keysRequestSeqRef.current) {
        if (keysError) {
          message.error(t('plugins.apiKeys.loadFailed', { error: keysError }));
        } else if (customError) {
          message.warning(t('plugins.apiKeys.channelsLoadFailed', { error: customError }));
        } else if (!hasProviderPlugins) {
          // With no provider plugins there is no background phase to finish
          // the refresh, so the custom-only result owns the toast.
          message.success(t('plugins.page.notice.refreshed'));
        }
      }

      // Provider rows load after the keys are already on screen. A provider
      // failure only marks the channel editor and never holds up the loading
      // state that the finally block below clears.
      if (hasProviderPlugins) {
        void loadProviderChannels(channelsSeq).then((providerError) => {
          if (!manual || channelsSeq !== channelsRequestSeqRef.current) {
            return;
          }
          if (providerError) {
            message.warning(
              t('plugins.apiKeys.channelsLoadFailed', { error: providerError }),
            );
          } else if (!keysError && !customError) {
            message.success(t('plugins.page.notice.refreshed'));
          }
        });
      }
    } finally {
      if (loadSeq === loadSeqRef.current) {
        setLoading(false);
        setRefreshing(false);
      }
    }
  }, [
    applyCustomChannels,
    applyListResponse,
    hasProviderPlugins,
    loadProviderChannels,
    message,
    t,
  ]);

  const reloadChannels = React.useCallback(async () => {
    const channelsSeq = channelsRequestSeqRef.current + 1;
    channelsRequestSeqRef.current = channelsSeq;
    setChannelsReloading(true);
    try {
      const [customResult] = await Promise.allSettled([listCustomChannels()]);
      if (channelsSeq !== channelsRequestSeqRef.current) {
        return;
      }
      if (customResult.status === 'fulfilled') {
        applyCustomChannels(customResult.value);
      } else {
        const customError = formatPluginError(customResult.reason);
        providerChannelsErrorRef.current = null;
        setChannelsLoadError(customError);
      }
    } finally {
      if (channelsSeq === channelsRequestSeqRef.current) {
        setChannelsReloading(false);
      }
    }
    // The editor opens with the custom options right away; plugin names join
    // them when the shared provider cache answers.
    if (hasProviderPlugins) {
      void loadProviderChannels(channelsSeq);
    }
  }, [applyCustomChannels, hasProviderPlugins, loadProviderChannels]);

  React.useEffect(() => {
    if (!active) {
      return;
    }
    void loadAll(false);
  }, [active, loadAll, refreshKey]);

  // Portal modals would stay on screen while this keep-alive stage is hidden.
  React.useEffect(() => {
    if (active) {
      return;
    }
    setEditorOpen(false);
    setEditorTarget(null);
    setUsageTarget(null);
    setRevealState(null);
    setAllowlistOpen(false);
  }, [active]);

  const enabledKeyCount = items.filter((item) => item.enabled).length;
  const disabledKeyCount = items.length - enabledKeyCount;

  const filteredItems = React.useMemo(
    () => filterApiKeys(items, search, statusFilter, channelNameById),
    [channelNameById, items, search, statusFilter],
  );

  const networkListenAddress = `${
    gatewayListenHost.trim() || (allowRemote ? '0.0.0.0' : '127.0.0.1')
  }:${gatewayListenPort}`;
  const visibleAllowedIps = allowedIps.slice(0, 2);
  const extraAllowedIpCount = allowedIps.length - visibleAllowedIps.length;

  const replaceItem = (updated: PluginApiKeyView) => {
    keysRequestSeqRef.current += 1;
    setItems((current) => {
      const exists = current.some((item) => item.id === updated.id);
      return exists
        ? current.map((item) => (item.id === updated.id ? updated : item))
        : [...current, updated];
    });
  };

  const handleToggleAuth = async (enabled: boolean) => {
    if (authBusy) {
      return;
    }
    const remoteAccessWasOn = allowRemote;
    setAuthBusy(true);
    try {
      const response = await setPluginApiKeyAuthEnabled(enabled);
      keysRequestSeqRef.current += 1;
      applyListResponse(response);
      // Turning auth off also drops remote access and returns the gateway to
      // loopback; say so explicitly instead of a generic "turned off" toast.
      if (!response.authEnabled && remoteAccessWasOn) {
        message.success(t('plugins.apiKeys.network.authDisabledRemoteToast'));
      } else {
        message.success(
          response.authEnabled
            ? t('plugins.apiKeys.auth.enabledToast')
            : t('plugins.apiKeys.auth.disabledToast'),
        );
      }
    } catch (error) {
      message.error(
        t('plugins.apiKeys.auth.toggleFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setAuthBusy(false);
    }
  };

  const handleToggleNetworkAccess = async (checked: boolean) => {
    if (networkBusy) {
      return;
    }
    setNetworkBusy(true);
    try {
      const response = await setPluginApiKeyNetworkAccess({ allowRemote: checked });
      keysRequestSeqRef.current += 1;
      applyListResponse(response);
      if (!checked) {
        message.success(t('plugins.apiKeys.network.remoteDisabledToast'));
      } else if (response.gatewayRunning) {
        message.success(t('plugins.apiKeys.network.remoteEnabledRunningToast'));
      } else {
        message.success(t('plugins.apiKeys.network.remoteEnabledStoppedToast'));
      }
    } catch (error) {
      message.error(
        t('plugins.apiKeys.network.toggleFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setNetworkBusy(false);
    }
  };

  const handleAllowlistSaved = (response: PluginApiKeyListResponse) => {
    keysRequestSeqRef.current += 1;
    applyListResponse(response);
    setAllowlistOpen(false);
    message.success(t('plugins.apiKeys.network.allowlistSavedToast'));
  };

  const handleToggleKey = async (item: PluginApiKeyView, enabled: boolean) => {
    setTogglingId(item.id);
    try {
      const updated = await setPluginApiKeyEnabled(item.id, enabled);
      replaceItem(updated);
      message.success(
        updated.enabled
          ? t('plugins.apiKeys.enableSuccess', { name: updated.name })
          : t('plugins.apiKeys.disableSuccess', { name: updated.name }),
      );
    } catch (error) {
      message.error(
        t('plugins.apiKeys.toggleFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setTogglingId(null);
    }
  };

  const handleReveal = async (item: PluginApiKeyView) => {
    setSecretBusyId(item.id);
    try {
      const secretKey = await revealPluginApiKey(item.id);
      setRevealState({ secretKey, name: item.name, mode: 'view' });
    } catch (error) {
      message.error(
        t('plugins.apiKeys.revealFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setSecretBusyId(null);
    }
  };

  const handleCopyKey = async (item: PluginApiKeyView) => {
    setSecretBusyId(item.id);
    try {
      const secretKey = await revealPluginApiKey(item.id);
      await copyTextToClipboard(secretKey);
      message.success(t('plugins.apiKeys.copySuccess'));
    } catch (error) {
      message.error(
        t('plugins.apiKeys.copyFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setSecretBusyId(null);
    }
  };

  const handleDelete = (item: PluginApiKeyView) => {
    modal.confirm({
      title: t('plugins.apiKeys.deleteConfirmTitle'),
      content: t('plugins.apiKeys.deleteConfirmContent', { name: item.name }),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          await deletePluginApiKey(item.id);
          keysRequestSeqRef.current += 1;
          setItems((current) => current.filter((entry) => entry.id !== item.id));
          message.success(t('plugins.apiKeys.deleteSuccess'));
        } catch (error) {
          message.error(
            t('plugins.apiKeys.deleteFailed', { error: formatPluginError(error) }),
          );
        }
      },
    });
  };

  const handleRotate = (item: PluginApiKeyView) => {
    modal.confirm({
      title: t('plugins.apiKeys.rotateConfirmTitle'),
      content: t('plugins.apiKeys.rotateConfirmContent', { name: item.name }),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      onOk: async () => {
        try {
          const created = await rotatePluginApiKey(item.id);
          replaceItem(created.item);
          setRevealState({
            secretKey: created.secretKey,
            name: created.item.name,
            mode: 'rotated',
          });
          message.success(t('plugins.apiKeys.rotateSuccess'));
        } catch (error) {
          message.error(
            t('plugins.apiKeys.rotateFailed', { error: formatPluginError(error) }),
          );
        }
      },
    });
  };

  const openCreate = () => {
    setEditorTarget(null);
    setEditorOpen(true);
    // A newly installed channel must be selectable without a page refresh.
    void reloadChannels();
  };

  const openEdit = (item: PluginApiKeyView) => {
    setEditorTarget(item);
    setEditorOpen(true);
    void reloadChannels();
  };

  const closeEditor = () => {
    setEditorOpen(false);
    setEditorTarget(null);
  };

  const buildMoreMenu = (): MenuProps['items'] => {
    const rotateLabel = t('plugins.apiKeys.actions.rotate');
    return [
      {
        key: 'rotate',
        disabled: !authEnabled,
        icon: <RefreshCw size={13} aria-hidden="true" />,
        label: authEnabled
          ? rotateLabel
          : (
            <Tooltip title={t('plugins.apiKeys.actions.rotateDisabled')} placement="left">
              <span>{rotateLabel}</span>
            </Tooltip>
          ),
      },
      { type: 'divider' },
      {
        key: 'delete',
        danger: true,
        icon: <Trash2 size={13} aria-hidden="true" />,
        label: t('plugins.apiKeys.actions.delete'),
      },
    ];
  };

  const renderChannelCell = (item: PluginApiKeyView) => {
    const labels = resolveApiKeyChannelLabels(item.allowedChannelIds, channelNameById);
    if (labels.length === 0) {
      return (
        <Tooltip title={t('plugins.apiKeys.allChannels')}>
          <span className={`${styles.channelPill} ${styles.channelPillNeutral}`}>
            {t('plugins.apiKeys.allChannels')}
          </span>
        </Tooltip>
      );
    }
    const visible = labels.slice(0, 2);
    const extra = labels.length - visible.length;
    const tooltip = labels
      .map((label) => (label.missing
        ? t('plugins.apiKeys.channelUnavailable', { name: label.label })
        : label.label))
      .join(' · ');
    return (
      <Tooltip title={tooltip}>
        <span className={styles.channelCellBody}>
          {visible.map((label) => (
            <span
              key={label.id}
              className={`${styles.channelPill} ${label.missing ? styles.channelPillMissing : ''}`}
            >
              {label.label}
            </span>
          ))}
          {extra > 0 ? (
            <span className={styles.channelMore}>+{extra}</span>
          ) : null}
        </span>
      </Tooltip>
    );
  };

  const renderRow = (item: PluginApiKeyView) => {
    const lastUsedText = resolveApiKeyLastUsedText(
      item.usage.lastUsedAt,
      i18n.language,
      t('plugins.apiKeys.neverUsed'),
    );
    return (
      <div key={item.id} className={styles.tableRow}>
        <div className={styles.nameCell}>
          <span className={styles.nameText} title={item.name}>{item.name}</span>
          {item.remark ? (
            <span className={styles.remarkText} title={item.remark}>{item.remark}</span>
          ) : null}
          {item.allowedIps.length > 0 ? (
            <Tooltip
              title={t('plugins.apiKeys.ipBadgeTooltip', {
                list: item.allowedIps.join(' · '),
              })}
            >
              <span className={styles.ipBadge}>
                <Shield size={10} aria-hidden="true" />
                {t('plugins.apiKeys.ipBadgeCount', { count: item.allowedIps.length })}
              </span>
            </Tooltip>
          ) : null}
        </div>
        <div className={styles.keyCell}>
          <code className={styles.keyPreview} title={item.keyPreview}>{item.keyPreview}</code>
          <span className={styles.keyActions}>
            <Tooltip title={t('plugins.apiKeys.actions.viewKey')}>
              <button
                type="button"
                className={styles.rowIconButton}
                aria-label={t('plugins.apiKeys.actions.viewKey')}
                disabled={secretBusyId === item.id}
                onClick={() => void handleReveal(item)}
              >
                <Eye size={14} aria-hidden="true" />
              </button>
            </Tooltip>
            <Tooltip title={t('plugins.apiKeys.actions.copyKey')}>
              <button
                type="button"
                className={styles.rowIconButton}
                aria-label={t('plugins.apiKeys.actions.copyKey')}
                disabled={secretBusyId === item.id}
                onClick={() => void handleCopyKey(item)}
              >
                <Copy size={14} aria-hidden="true" />
              </button>
            </Tooltip>
          </span>
        </div>
        <div className={styles.channelsCell}>{renderChannelCell(item)}</div>
        <div className={styles.usageCell}>
          <button
            type="button"
            className={styles.usageButton}
            aria-label={t('plugins.apiKeys.actions.usage')}
            onClick={() => setUsageTarget(item)}
          >
            <span className={styles.usagePrimary}>
              {t('plugins.apiKeys.requestsShort', { value: item.usage.requestCount.toLocaleString() })}
            </span>
            <span className={styles.usageMeta}>
              {formatCompactTokenCount(item.usage.totalTokens)}
              {' · '}
              {formatUsdCost(item.usage.totalCostUsd)}
            </span>
          </button>
        </div>
        <div className={styles.statusCell}>
          <Tooltip
            title={!authEnabled ? t('plugins.apiKeys.actions.rotateDisabled') : undefined}
          >
            <span className={styles.statusControls}>
              {!authEnabled ? (
                <span className={`${styles.statusPill} ${styles.statusPillInactive}`}>
                  {t('plugins.apiKeys.inactive')}
                </span>
              ) : null}
              <Switch
                size="small"
                checked={item.enabled}
                disabled={!authEnabled}
                loading={togglingId === item.id}
                aria-label={item.enabled
                  ? t('plugins.apiKeys.enabled')
                  : t('plugins.apiKeys.disabled')}
                onChange={(checked) => void handleToggleKey(item, checked)}
              />
            </span>
          </Tooltip>
        </div>
        <div className={styles.lastUsedCell}>
          <span className={styles.lastUsedText} title={lastUsedText}>{lastUsedText}</span>
        </div>
        <div className={styles.actionsCell}>
          <Tooltip title={t('plugins.apiKeys.actions.usage')}>
            <button
              type="button"
              className={styles.rowIconButton}
              aria-label={t('plugins.apiKeys.actions.usage')}
              onClick={() => setUsageTarget(item)}
            >
              <BarChart3 size={14} aria-hidden="true" />
            </button>
          </Tooltip>
          <Tooltip title={t('plugins.apiKeys.actions.edit')}>
            <button
              type="button"
              className={styles.rowIconButton}
              aria-label={t('plugins.apiKeys.actions.edit')}
              onClick={() => openEdit(item)}
            >
              <Pencil size={14} aria-hidden="true" />
            </button>
          </Tooltip>
          <Dropdown
            menu={{
              items: buildMoreMenu(),
              onClick: ({ key }) => {
                if (key === 'rotate') {
                  handleRotate(item);
                } else if (key === 'delete') {
                  handleDelete(item);
                }
              },
            }}
            trigger={['click']}
          >
            <button
              type="button"
              className={styles.rowIconButton}
              aria-label={t('plugins.apiKeys.actions.more')}
            >
              <MoreHorizontal size={14} aria-hidden="true" />
            </button>
          </Dropdown>
        </div>
      </div>
    );
  };

  return (
    <div className={styles.view}>
      <div className={styles.pageHeader}>
        <div className={styles.pageHeading}>
          <h2 className={styles.pageTitle}>{t('plugins.apiKeys.title')}</h2>
          <p className={styles.pageSubtitle}>{t('plugins.apiKeys.subtitle')}</p>
        </div>
        <div className={styles.headerActions}>
          <div className={styles.authSwitchGroup}>
            <span className={styles.authSwitchLabel}>{t('plugins.apiKeys.auth.label')}</span>
            <Switch
              size="small"
              checked={authEnabled}
              loading={authBusy}
              aria-label={t('plugins.apiKeys.auth.label')}
              onChange={(checked) => void handleToggleAuth(checked)}
            />
            <span
              className={`${styles.authState} ${
                authEnabled ? styles.authStateOn : styles.authStateOff
              }`}
            >
              {authEnabled
                ? t('plugins.apiKeys.auth.enabled')
                : t('plugins.apiKeys.auth.disabled')}
            </span>
          </div>
          <Tooltip
            title={!authEnabled ? t('plugins.apiKeys.network.authRequired') : undefined}
          >
            <div className={styles.authSwitchGroup}>
              <span className={styles.authSwitchLabel}>
                {t('plugins.apiKeys.network.label')}
              </span>
              <Switch
                size="small"
                checked={allowRemote}
                disabled={!authEnabled}
                loading={networkBusy}
                aria-label={t('plugins.apiKeys.network.label')}
                onChange={(checked) => void handleToggleNetworkAccess(checked)}
              />
              <span
                className={`${styles.authState} ${
                  allowRemote ? styles.authStateOn : styles.authStateOff
                }`}
              >
                {allowRemote ? '0.0.0.0' : '127.0.0.1'}
              </span>
            </div>
          </Tooltip>
          <Tooltip title={!authEnabled ? t('plugins.apiKeys.addDisabled') : undefined}>
            <span className={styles.tooltipHost}>
              <button
                type="button"
                className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
                disabled={!authEnabled}
                onClick={openCreate}
              >
                <Plus size={15} aria-hidden="true" />
                <span>{t('plugins.apiKeys.add')}</span>
              </button>
            </span>
          </Tooltip>
          <Tooltip title={t('common.refresh')}>
            <button
              type="button"
              className={styles.iconButton}
              aria-label={t('common.refresh')}
              disabled={refreshing}
              onClick={() => void loadAll(true)}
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

      {!authEnabled ? (
        <InlineNotice
          type="info"
          title={t('plugins.apiKeys.auth.disabledNotice')}
        />
      ) : null}
      {authEnabled && enabledKeyCount === 0 ? (
        <InlineNotice
          type="warning"
          title={t('plugins.apiKeys.auth.noEnabledKey')}
        />
      ) : null}

      {authEnabled && allowRemote ? (
        <div className={styles.networkBar}>
          <span className={styles.networkIcon} aria-hidden="true">
            {allowedIps.length > 0 ? <Shield size={14} /> : <Globe size={14} />}
          </span>
          <div className={styles.networkBody}>
            <span className={styles.networkLine}>
              <span className={styles.networkStatus}>
                {gatewayRunning
                  ? t('plugins.apiKeys.network.listening', {
                    address: networkListenAddress,
                  })
                  : t('plugins.apiKeys.network.notRunning', {
                    address: networkListenAddress,
                  })}
              </span>
              <Tooltip
                title={allowedIps.length > 0 ? allowedIps.join(' · ') : undefined}
              >
                <span
                  className={`${styles.networkIpPill} ${
                    allowedIps.length === 0 ? styles.networkIpPillNeutral : ''
                  }`}
                >
                  <Shield size={11} aria-hidden="true" />
                  {allowedIps.length === 0
                    ? t('plugins.apiKeys.network.allowAll')
                    : `${visibleAllowedIps.join(' · ')}${
                      extraAllowedIpCount > 0 ? ` +${extraAllowedIpCount}` : ''
                    }`}
                </span>
              </Tooltip>
              <span className={styles.networkHint}>
                {t('plugins.apiKeys.network.scopeHint')}
              </span>
            </span>
          </div>
          <button
            type="button"
            className={styles.networkAction}
            onClick={() => setAllowlistOpen(true)}
          >
            <Shield size={13} aria-hidden="true" />
            <span>{t('plugins.apiKeys.network.configure')}</span>
          </button>
        </div>
      ) : null}

      <div className={styles.filterBar}>
        <Input
          allowClear
          value={searchInput}
          onChange={(event) => setSearchInput(event.target.value)}
          prefix={<Search size={14} aria-hidden="true" />}
          placeholder={t('plugins.apiKeys.searchPlaceholder')}
          aria-label={t('plugins.apiKeys.searchPlaceholder')}
          className={styles.searchInput}
        />
        <div
          className={styles.segmented}
          role="group"
          aria-label={t('plugins.apiKeys.filter.label')}
        >
          <button
            type="button"
            className={`${styles.segmentButton} ${
              statusFilter === 'all' ? styles.segmentButtonActive : ''
            }`}
            aria-pressed={statusFilter === 'all'}
            onClick={() => setStatusFilter('all')}
          >
            <span>{t('plugins.apiKeys.filter.all')}</span>
            <span className={styles.segmentCount}>{items.length}</span>
          </button>
          <button
            type="button"
            className={`${styles.segmentButton} ${
              statusFilter === 'enabled' ? styles.segmentButtonActive : ''
            }`}
            aria-pressed={statusFilter === 'enabled'}
            onClick={() => setStatusFilter('enabled')}
          >
            <span>{t('plugins.apiKeys.filter.enabled')}</span>
            <span className={styles.segmentCount}>{enabledKeyCount}</span>
          </button>
          <button
            type="button"
            className={`${styles.segmentButton} ${
              statusFilter === 'disabled' ? styles.segmentButtonActive : ''
            }`}
            aria-pressed={statusFilter === 'disabled'}
            onClick={() => setStatusFilter('disabled')}
          >
            <span>{t('plugins.apiKeys.filter.disabled')}</span>
            <span className={styles.segmentCount}>{disabledKeyCount}</span>
          </button>
        </div>
        {items.length > 0 ? (
          <div className={styles.filterActions}>
            <span className={styles.summaryText}>
              {t('plugins.apiKeys.summary', { count: filteredItems.length })}
            </span>
          </div>
        ) : null}
      </div>

      {loadError ? (
        <InlineNotice
          type="error"
          title={t('plugins.apiKeys.loadFailed', { error: loadError })}
          action={(
            <button
              type="button"
              className={styles.textButton}
              onClick={() => void loadAll(false)}
            >
              {t('common.retry')}
            </button>
          )}
        />
      ) : null}

      {channelsLoadError ? (
        <div className={styles.noticeWarning} role="alert">
          <TriangleAlert size={15} aria-hidden="true" />
          <span className={styles.noticeText}>
            {t('plugins.apiKeys.channelsLoadFailed', { error: channelsLoadError })}
          </span>
          <button
            type="button"
            className={styles.textButton}
            disabled={channelsReloading}
            onClick={() => void reloadChannels()}
          >
            {channelsReloading ? t('plugins.apiKeys.channelsReloading') : t('common.retry')}
          </button>
        </div>
      ) : null}

      {loading && items.length === 0 ? (
        <div className={styles.loading}>
          <Spin size="small" />
          <span>{t('common.loading')}</span>
        </div>
      ) : null}

      {!loading && !loadError && items.length === 0 ? (
        <div className={styles.empty}>
          <span className={styles.emptyIcon}>
            <KeyRound size={22} aria-hidden="true" />
          </span>
          <div className={styles.emptyTitle}>{t('plugins.apiKeys.emptyTitle')}</div>
          <p className={styles.emptyDesc}>{t('plugins.apiKeys.emptyDesc')}</p>
          <Tooltip title={!authEnabled ? t('plugins.apiKeys.addDisabled') : undefined}>
            <span className={styles.tooltipHost}>
              <button
                type="button"
                className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
                disabled={!authEnabled}
                onClick={openCreate}
              >
                <Plus size={15} aria-hidden="true" />
                <span>{t('plugins.apiKeys.add')}</span>
              </button>
            </span>
          </Tooltip>
        </div>
      ) : null}

      {items.length > 0 ? (
        filteredItems.length === 0 ? (
          <div className={styles.inlineEmpty}>{t('plugins.apiKeys.filteredEmpty')}</div>
        ) : (
          <div
            className={`${styles.tableCard} ${!authEnabled ? styles.tableCardInactive : ''}`}
            role="region"
            aria-label={t('plugins.apiKeys.title')}
          >
            <div className={styles.tableHeader}>
              <span>{t('plugins.apiKeys.table.name')}</span>
              <span>{t('plugins.apiKeys.table.key')}</span>
              <span>{t('plugins.apiKeys.table.channels')}</span>
              <span>{t('plugins.apiKeys.table.usage')}</span>
              <span>{t('plugins.apiKeys.table.status')}</span>
              <span>{t('plugins.apiKeys.table.lastUsed')}</span>
              <span className={styles.tableHeaderActions}>
                {t('plugins.apiKeys.table.actions')}
              </span>
            </div>
            {filteredItems.map(renderRow)}
          </div>
        )
      ) : null}

      <ApiKeyEditorModal
        open={editorOpen}
        apiKey={editorTarget}
        channels={channelOptions}
        onClose={closeEditor}
        onSaved={(result) => {
          replaceItem(result.item);
          closeEditor();
          if (result.secretKey) {
            setRevealState({
              secretKey: result.secretKey,
              name: result.item.name,
              mode: 'created',
            });
          }
        }}
      />
      <ApiKeyRevealModal
        open={Boolean(revealState)}
        secretKey={revealState?.secretKey ?? ''}
        apiKeyName={revealState?.name ?? ''}
        mode={revealState?.mode ?? 'view'}
        allowRemote={allowRemote}
        lanAddresses={lanAddresses}
        gatewayListenPort={gatewayListenPort}
        onClose={() => setRevealState(null)}
      />
      <ApiKeyUsageModal
        open={Boolean(usageTarget)}
        apiKey={usageTarget}
        onClose={() => setUsageTarget(null)}
      />
      <ApiKeyNetworkAllowlistModal
        open={allowlistOpen}
        allowedIps={allowedIps}
        lanAddresses={lanAddresses}
        onClose={() => setAllowlistOpen(false)}
        onSaved={handleAllowlistSaved}
      />
    </div>
  );
};

export default PluginApiKeysView;
