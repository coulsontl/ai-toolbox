import React from 'react';
import { App, Button, Input, Select, Spin, Table, Tooltip } from '@/ui';
import type { ColumnsType, ColumnType } from '@/ui';
import {
  Activity,
  Loader2,
  Lock,
  Pencil,
  Plus,
  Trash2,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import { AppSearchInput } from '@/components/common/AppInput';
import { AppSwitch } from '@/components/common/AppSwitch';
import {
  computeResizableTableScrollX,
  ResizableTableHeaderCell,
  useResizableColumns,
  type ColumnWidthSpecs,
  type ResizableTableHeaderCellProps,
} from '@/components/common/TableColumnResize';
import {
  deleteProxyProfile,
  getProxyProfileReferences,
  getSettings,
  listProxyProfiles,
  saveProxyTestUrl,
  testProxyProfile,
  toggleProxyProfile,
  type ProxyMode,
  type ProxyProfile,
  type ProxyProfileReferences,
  type ProxyPoolSnapshot,
  type ProxyProtocol,
  type ProxyTestResult,
} from '@/services';
import { useSettingsStore } from '@/stores';
import { formatProxyAddress } from '../utils/proxyPoolHelpers';
import ProxyProfileEditorModal from './ProxyProfileEditorModal';
import styles from './NetworkProxySettings.module.less';

type GlobalProxySelectionMode = 'system' | 'direct' | 'profile';

type NetworkProxyColumnKey = 'name' | 'address' | 'status' | 'enabled' | 'actions';

const NETWORK_PROXY_COLUMN_WIDTHS_STORAGE_KEY = 'ai-toolbox:settings-network-proxies:column-widths';
const NETWORK_PROXY_TABLE_MIN_SCROLL_X = 760;

const NETWORK_PROXY_COLUMN_WIDTH_SPECS: ColumnWidthSpecs<NetworkProxyColumnKey> = {
  name: { minWidth: 88 },
  address: { minWidth: 100 },
  status: { minWidth: 88 },
  enabled: { minWidth: 56 },
  actions: { minWidth: 84 },
};

const NETWORK_PROXY_COLUMN_DEFAULT_WIDTHS: Record<NetworkProxyColumnKey, number> = {
  name: 190,
  address: 210,
  status: 190,
  enabled: 84,
  actions: 128,
};

const NETWORK_PROXY_COLUMN_SCROLL_COLUMNS: readonly { key: NetworkProxyColumnKey; defaultWidth: number }[] =
  (Object.keys(NETWORK_PROXY_COLUMN_DEFAULT_WIDTHS) as NetworkProxyColumnKey[]).map((key) => ({
    key,
    defaultWidth: NETWORK_PROXY_COLUMN_DEFAULT_WIDTHS[key],
  }));

interface NormalizedProxyReferences {
  global: boolean;
  channels: string[];
  accounts: string[];
}

const formatErrorDetail = (error: unknown): string => {
  if (error instanceof Error && error.message.trim()) {
    return error.message;
  }
  if (typeof error === 'string' && error.trim()) {
    return error;
  }
  return '';
};

const GLOBAL_REFERENCE_LABELS = new Set(['global settings', 'global']);

/**
 * The backend returns flat reference labels: `"Global settings"`, channel
 * names / provider ids, and account rows shaped `"<provider> / <account>"`.
 */
const normalizeProxyReferences = (
  references: ProxyProfileReferences | null | undefined,
): NormalizedProxyReferences => {
  let global = false;
  const channels: string[] = [];
  const accounts: string[] = [];
  for (const raw of references ?? []) {
    const entry = String(raw ?? '').trim();
    if (!entry) {
      continue;
    }
    if (GLOBAL_REFERENCE_LABELS.has(entry.toLowerCase())) {
      global = true;
      continue;
    }
    if (entry.includes(' / ')) {
      accounts.push(entry);
    } else {
      channels.push(entry);
    }
  }
  return {
    global,
    channels: Array.from(new Set(channels)),
    accounts: Array.from(new Set(accounts)),
  };
};

const resolveProfileTestResult = (
  updated: ProxyProfile | null | undefined,
): ProxyTestResult | null => updated?.lastTest ?? null;

const NetworkProxySettings: React.FC = () => {
  const { t } = useTranslation();
  const { message, modal } = App.useApp();

  const proxyMode = useSettingsStore((state) => state.proxyMode);
  const activeProxyId = useSettingsStore((state) => state.activeProxyId);
  const setGlobalProxy = useSettingsStore((state) => state.setGlobalProxy);
  const initSettings = useSettingsStore((state) => state.initSettings);

  const [snapshot, setSnapshot] = React.useState<ProxyPoolSnapshot | null>(null);
  const [loading, setLoading] = React.useState(true);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [searchInput, setSearchInput] = React.useState('');
  const [protocolFilter, setProtocolFilter] = React.useState<'all' | ProxyProtocol>('all');
  const [testingIds, setTestingIds] = React.useState<Set<string>>(new Set());
  const [batchTesting, setBatchTesting] = React.useState(false);
  const [togglingIds, setTogglingIds] = React.useState<Set<string>>(new Set());
  const [deletingId, setDeletingId] = React.useState<string | null>(null);
  const [editorOpen, setEditorOpen] = React.useState(false);
  const [editingProfile, setEditingProfile] = React.useState<ProxyProfile | null>(null);
  const [testUrlDraft, setTestUrlDraft] = React.useState('');
  const [savingTestUrl, setSavingTestUrl] = React.useState(false);
  const [globalSaving, setGlobalSaving] = React.useState(false);
  const [globalError, setGlobalError] = React.useState<string | null>(null);

  const loadSeqRef = React.useRef(0);
  const testUrlDraftRef = React.useRef('');
  const testUrlDirtyRef = React.useRef(false);
  const savingTestUrlRef = React.useRef(false);
  const globalSavingRef = React.useRef(false);
  const { columnWidths, resizingKey, startResize, resetColumnWidth } = useResizableColumns<NetworkProxyColumnKey>({
    storageKey: NETWORK_PROXY_COLUMN_WIDTHS_STORAGE_KEY,
    specs: NETWORK_PROXY_COLUMN_WIDTH_SPECS,
  });
  const tableComponents = React.useMemo(
    () => ({ header: { cell: ResizableTableHeaderCell } }),
    [],
  );

  /**
   * Re-read the global proxy fields from persisted settings after a
   * backend-side change (legacy proxy_url migration on first pool access,
   * active profile deletion). `initSettings` only runs once per session, so
   * once initialized we refresh the proxy fields with `getSettings()`.
   */
  const syncGlobalProxyFromBackend = React.useCallback(async () => {
    if (!useSettingsStore.getState().isInitialized) {
      await initSettings();
      return;
    }
    const latest = await getSettings();
    useSettingsStore.setState({
      proxyMode: latest.proxy_mode ?? 'system',
      activeProxyId: latest.active_proxy_id ?? null,
    });
  }, [initSettings]);

  const loadSnapshot = React.useCallback(async (showSpinner: boolean) => {
    const seq = loadSeqRef.current + 1;
    loadSeqRef.current = seq;
    if (showSpinner) {
      setLoading(true);
    }
    try {
      const next = await listProxyProfiles();
      if (seq !== loadSeqRef.current) {
        return;
      }
      setSnapshot({
        profiles: Array.isArray(next?.profiles) ? next.profiles : [],
        testUrl: next?.testUrl ?? '',
        defaultTestUrl: next?.defaultTestUrl ?? '',
      });
      setLoadError(null);
      if (!testUrlDirtyRef.current) {
        const nextTestUrl = next?.testUrl ?? '';
        testUrlDraftRef.current = nextTestUrl;
        setTestUrlDraft(nextTestUrl);
      }
      void syncGlobalProxyFromBackend().catch((error) => {
        console.error('Failed to refresh global proxy settings:', error);
      });
    } catch (error) {
      if (seq !== loadSeqRef.current) {
        return;
      }
      console.error('Failed to load proxy profiles:', error);
      setLoadError(formatErrorDetail(error) || String(error));
    } finally {
      if (seq === loadSeqRef.current) {
        setLoading(false);
      }
    }
  }, [syncGlobalProxyFromBackend]);

  React.useEffect(() => {
    void loadSnapshot(true);
  }, [loadSnapshot]);

  const profiles = snapshot?.profiles ?? [];
  const enabledProfiles = React.useMemo(
    () => profiles.filter((profile) => profile.enabled),
    [profiles],
  );
  const selectedGlobalMode: GlobalProxySelectionMode = proxyMode === 'custom'
    ? 'profile'
    : proxyMode;
  const activeProfile = activeProxyId
    ? profiles.find((profile) => profile.id === activeProxyId)
    : undefined;
  const activeProfileUsable = Boolean(activeProfile?.enabled);
  const showActiveProfileWarning = selectedGlobalMode === 'profile'
    && enabledProfiles.length > 0
    && Boolean(activeProxyId)
    && !activeProfileUsable;

  const filteredProfiles = React.useMemo(() => {
    const needle = searchInput.trim().toLowerCase();
    return profiles.filter((profile) => {
      if (protocolFilter !== 'all' && profile.protocol !== protocolFilter) {
        return false;
      }
      if (!needle) {
        return true;
      }
      const haystack = `${profile.name ?? ''} ${formatProxyAddress(profile)} ${profile.username ?? ''}`
        .toLowerCase();
      return haystack.includes(needle);
    });
  }, [profiles, protocolFilter, searchInput]);

  const patchProfile = React.useCallback((id: string, patch: Partial<ProxyProfile>) => {
    setSnapshot((prev) => {
      if (!prev) {
        return prev;
      }
      return {
        ...prev,
        profiles: prev.profiles.map((profile) => (
          profile.id === id ? { ...profile, ...patch } : profile
        )),
      };
    });
  }, []);

  const persistGlobalProxy = async (mode: ProxyMode, nextActiveProxyId: string | null) => {
    if (globalSavingRef.current) {
      return;
    }
    globalSavingRef.current = true;
    setGlobalSaving(true);
    setGlobalError(null);
    try {
      await setGlobalProxy(mode, nextActiveProxyId);
    } catch (error) {
      console.error('Failed to save global proxy settings:', error);
      const detail = formatErrorDetail(error) || String(error);
      setGlobalError(detail);
      message.error(t('settings.network.global.saveFailed', { error: detail }));
    } finally {
      globalSavingRef.current = false;
      setGlobalSaving(false);
    }
  };

  const handleGlobalModeChange = (nextMode: GlobalProxySelectionMode) => {
    if (nextMode === selectedGlobalMode) {
      return;
    }
    if (nextMode === 'profile') {
      const nextProfileId = activeProfile?.enabled
        ? activeProfile.id
        : enabledProfiles[0]?.id;
      if (!nextProfileId) {
        setGlobalError(null);
        message.warning(t('settings.network.global.noEnabledProfiles'));
        return;
      }
      void persistGlobalProxy('custom', nextProfileId);
      return;
    }
    void persistGlobalProxy(nextMode, activeProxyId ?? null);
  };

  const handleTestUrlInputChange = (value: string) => {
    testUrlDraftRef.current = value;
    testUrlDirtyRef.current = true;
    setTestUrlDraft(value);
  };

  const persistTestUrl = async (rawValue: string) => {
    if (!snapshot || savingTestUrlRef.current) {
      return;
    }
    const trimmed = rawValue.trim();
    if (trimmed === snapshot.testUrl) {
      testUrlDraftRef.current = trimmed;
      testUrlDirtyRef.current = false;
      setTestUrlDraft(trimmed);
      return;
    }
    savingTestUrlRef.current = true;
    setSavingTestUrl(true);
    try {
      const saved = await saveProxyTestUrl(trimmed);
      const nextTestUrl = typeof saved === 'string' && saved.trim() ? saved : trimmed;
      testUrlDraftRef.current = nextTestUrl;
      testUrlDirtyRef.current = false;
      setTestUrlDraft(nextTestUrl);
      setSnapshot((prev) => (prev ? { ...prev, testUrl: nextTestUrl } : prev));
      message.success(t('settings.network.global.testUrlSaved'));
    } catch (error) {
      console.error('Failed to save proxy test URL:', error);
      const detail = formatErrorDetail(error) || String(error);
      message.error(t('settings.network.global.testUrlSaveFailed', { error: detail }));
    } finally {
      savingTestUrlRef.current = false;
      setSavingTestUrl(false);
    }
  };

  const handleResetTestUrl = () => {
    const defaultTestUrl = snapshot?.defaultTestUrl ?? '';
    if (!defaultTestUrl) {
      return;
    }
    testUrlDraftRef.current = defaultTestUrl;
    setTestUrlDraft(defaultTestUrl);
    testUrlDirtyRef.current = true;
    void persistTestUrl(defaultTestUrl);
  };

  const handleTestProfile = async (profile: ProxyProfile) => {
    if (testingIds.has(profile.id) || batchTesting) {
      return;
    }
    setTestingIds((prev) => new Set(prev).add(profile.id));
    try {
      const updated = await testProxyProfile(profile.id);
      const result = resolveProfileTestResult(updated);
      patchProfile(profile.id, result
        ? { ...updated, lastTest: result }
        : {
          lastTest: {
            ok: false,
            error: t('settings.network.testInvokeFailed'),
            testedAt: new Date().toISOString(),
          },
        });
    } catch (error) {
      console.error('Failed to test proxy profile:', error);
      patchProfile(profile.id, {
        lastTest: {
          ok: false,
          error: formatErrorDetail(error) || t('settings.network.testInvokeFailed'),
          testedAt: new Date().toISOString(),
        },
      });
    } finally {
      setTestingIds((prev) => {
        const next = new Set(prev);
        next.delete(profile.id);
        return next;
      });
    }
  };

  const handleTestAll = async () => {
    if (batchTesting || filteredProfiles.length === 0) {
      return;
    }
    const targets = [...filteredProfiles];
    const targetIds = targets.map((profile) => profile.id);
    setBatchTesting(true);
    setTestingIds((prev) => {
      const next = new Set(prev);
      targetIds.forEach((id) => next.add(id));
      return next;
    });
    let rejectedCount = 0;
    try {
      const settled = await Promise.allSettled(
        targets.map(async (profile) => {
          try {
            const updated = await testProxyProfile(profile.id);
            const result = resolveProfileTestResult(updated);
            if (!result) {
              return {
                id: profile.id,
                profile: updated,
                result: {
                  ok: false,
                  error: t('settings.network.testInvokeFailed'),
                  testedAt: new Date().toISOString(),
                },
                rejected: false,
              };
            }
            return { id: profile.id, profile: updated, result, rejected: false };
          } catch (error) {
            return {
              id: profile.id,
              profile: null,
              result: {
                ok: false,
                error: formatErrorDetail(error) || t('settings.network.testInvokeFailed'),
                testedAt: new Date().toISOString(),
              },
              rejected: true,
            };
          }
        }),
      );
      const patches = new Map<string, Partial<ProxyProfile>>();
      for (const entry of settled) {
        if (entry.status === 'fulfilled') {
          const { id, profile: updatedProfile, result, rejected } = entry.value;
          if (rejected) {
            rejectedCount += 1;
          }
          patches.set(id, {
            ...(updatedProfile ?? {}),
            lastTest: result,
          });
        }
      }
      if (patches.size > 0) {
        setSnapshot((prev) => {
          if (!prev) {
            return prev;
          }
          return {
            ...prev,
            profiles: prev.profiles.map((profile) => {
              const patch = patches.get(profile.id);
              return patch ? { ...profile, ...patch } : profile;
            }),
          };
        });
      }
      if (rejectedCount > 0) {
        message.warning(t('settings.network.testAllPartialFailed', { count: rejectedCount }));
      }
    } finally {
      setTestingIds((prev) => {
        const next = new Set(prev);
        targetIds.forEach((id) => next.delete(id));
        return next;
      });
      setBatchTesting(false);
    }
  };

  const handleToggleProfile = async (profile: ProxyProfile, enabled: boolean) => {
    if (togglingIds.has(profile.id)) {
      return;
    }
    setTogglingIds((prev) => new Set(prev).add(profile.id));
    try {
      const updated = await toggleProxyProfile(profile.id, enabled);
      patchProfile(
        profile.id,
        updated && typeof updated === 'object' ? updated : { enabled },
      );
    } catch (error) {
      console.error('Failed to toggle proxy profile:', error);
      const detail = formatErrorDetail(error) || String(error);
      message.error(t('settings.network.toggleFailed', { error: detail }));
    } finally {
      setTogglingIds((prev) => {
        const next = new Set(prev);
        next.delete(profile.id);
        return next;
      });
    }
  };

  const handleDeleteProfile = async (profile: ProxyProfile) => {
    if (deletingId) {
      return;
    }
    setDeletingId(profile.id);
    let references: NormalizedProxyReferences;
    try {
      const raw = await getProxyProfileReferences(profile.id);
      references = normalizeProxyReferences(raw);
    } catch (error) {
      console.error('Failed to load proxy profile references:', error);
      const detail = formatErrorDetail(error) || String(error);
      message.error(t('settings.network.referencesLoadFailed', { error: detail }));
      setDeletingId(null);
      return;
    }
    setDeletingId(null);

    const displayName = profile.name?.trim() || profile.id;
    const hasReferences = references.global
      || references.channels.length > 0
      || references.accounts.length > 0;

    modal.confirm({
      title: t('settings.network.delete.title', { name: displayName }),
      icon: null,
      content: (
        <div className={styles.deleteConfirm}>
          <div className={styles.deleteConfirmText}>
            {hasReferences
              ? t('settings.network.delete.message')
              : t('settings.network.delete.noRefs')}
          </div>
          {hasReferences ? (
            <div className={styles.deleteRefList}>
              {references.global ? (
                <div className={styles.deleteRefGroup}>
                  <span className={styles.deleteRefLabel}>
                    {t('settings.network.delete.refGlobal')}
                  </span>
                </div>
              ) : null}
              {references.channels.length > 0 ? (
                <div className={styles.deleteRefGroup}>
                  <span className={styles.deleteRefLabel}>
                    {t('settings.network.delete.refChannels')}
                  </span>
                  <div className={styles.deleteRefItems}>
                    {references.channels.map((entry) => (
                      <div className={styles.deleteRefItem} key={`channel-${entry}`}>
                        {entry}
                      </div>
                    ))}
                  </div>
                </div>
              ) : null}
              {references.accounts.length > 0 ? (
                <div className={styles.deleteRefGroup}>
                  <span className={styles.deleteRefLabel}>
                    {t('settings.network.delete.refAccounts')}
                  </span>
                  <div className={styles.deleteRefItems}>
                    {references.accounts.map((entry) => (
                      <div className={styles.deleteRefItem} key={`account-${entry}`}>
                        {entry}
                      </div>
                    ))}
                  </div>
                </div>
              ) : null}
            </div>
          ) : null}
        </div>
      ),
      okText: t('common.delete'),
      okButtonProps: { danger: true },
      cancelText: t('common.cancel'),
      onOk: async () => {
        setDeletingId(profile.id);
        try {
          const deletedSnapshot = await deleteProxyProfile(profile.id);
          if (activeProxyId === profile.id) {
            try {
              await syncGlobalProxyFromBackend();
            } catch (refreshError) {
              console.error('Failed to refresh global proxy settings after delete:', refreshError);
            }
          }
          message.success(t('settings.network.deleteSuccess'));
          if (deletedSnapshot && Array.isArray(deletedSnapshot.profiles)) {
            setSnapshot({
              profiles: deletedSnapshot.profiles,
              testUrl: deletedSnapshot.testUrl ?? '',
              defaultTestUrl: deletedSnapshot.defaultTestUrl ?? '',
            });
            if (!testUrlDirtyRef.current) {
              const nextTestUrl = deletedSnapshot.testUrl ?? '';
              testUrlDraftRef.current = nextTestUrl;
              setTestUrlDraft(nextTestUrl);
            }
          } else {
            void loadSnapshot(false);
          }
        } catch (error) {
          console.error('Failed to delete proxy profile:', error);
          const detail = formatErrorDetail(error) || String(error);
          message.error(t('settings.network.deleteFailed', { error: detail }));
          throw error;
        } finally {
          setDeletingId(null);
        }
      },
    });
  };

  const openCreateEditor = () => {
    setEditingProfile(null);
    setEditorOpen(true);
  };

  const openEditEditor = (profile: ProxyProfile) => {
    setEditingProfile(profile);
    setEditorOpen(true);
  };

  const closeEditor = () => {
    setEditorOpen(false);
  };

  const handleProfileSaved = (saved: ProxyProfile) => {
    setEditorOpen(false);
    setEditingProfile(null);
    const savedName = saved?.name?.trim() || saved?.id || '';
    message.success(t('settings.network.editor.saved', { name: savedName }));
    void loadSnapshot(false);
  };

  const protocolFilterOptions = React.useMemo(
    () => [
      { value: 'all', label: t('settings.network.list.filterAll') },
      { value: 'http', label: 'HTTP' },
      { value: 'https', label: 'HTTPS' },
      { value: 'socks5', label: 'SOCKS5' },
    ],
    [t],
  );

  const globalModeOptions = React.useMemo(
    () => [
      { value: 'system', label: t('settings.network.global.modeSystem') },
      { value: 'direct', label: t('settings.network.global.modeDirect') },
      { value: 'profile', label: t('settings.network.global.modeProfile') },
    ],
    [t],
  );

  const resizableColumnProps = (
    columnKey: NetworkProxyColumnKey,
  ): Pick<ColumnType<ProxyProfile>, 'width' | 'onHeaderCell'> => ({
    width: columnWidths[columnKey] ?? NETWORK_PROXY_COLUMN_DEFAULT_WIDTHS[columnKey],
    onHeaderCell: () => ({
      resizable: true,
      resizing: resizingKey === columnKey,
      onResizeStart: (event: React.PointerEvent<HTMLSpanElement>) =>
        startResize(columnKey, event, NETWORK_PROXY_COLUMN_DEFAULT_WIDTHS[columnKey]),
      onResizeReset: () => resetColumnWidth(columnKey),
    } as ResizableTableHeaderCellProps),
  });

  const columns: ColumnsType<ProxyProfile> = [
    {
      title: t('settings.network.columns.name'),
      dataIndex: 'name',
      key: 'name',
      ...resizableColumnProps('name'),
      render: (_value, profile) => {
        const displayName = profile.name?.trim() || profile.id;
        const isActive = selectedGlobalMode === 'profile' && activeProxyId === profile.id;
        return (
          <div className={styles.profileNameCell}>
            <span className={styles.profileName} title={displayName}>{displayName}</span>
            <div className={styles.profileTags}>
              <span className={styles.protocolTag}>{profile.protocol.toUpperCase()}</span>
              {isActive ? (
                <span className={styles.activeTag}>{t('settings.network.list.activeTag')}</span>
              ) : null}
            </div>
          </div>
        );
      },
    },
    {
      title: t('settings.network.columns.address'),
      dataIndex: 'host',
      key: 'address',
      ...resizableColumnProps('address'),
      render: (_value, profile) => {
        const hasAuth = Boolean(profile.username || profile.password);
        const authTooltip = profile.username
          ? t('settings.network.authTooltip', { username: profile.username })
          : t('settings.network.authTooltipNoUsername');
        return (
          <div className={styles.addressCell}>
            <code className={styles.addressText}>{formatProxyAddress(profile)}</code>
            {hasAuth ? (
              <Tooltip title={authTooltip}>
                <span className={styles.authBadge}>
                  <Lock size={11} aria-hidden="true" />
                  {t('settings.network.authBadge')}
                </span>
              </Tooltip>
            ) : null}
          </div>
        );
      },
    },
    {
      title: t('settings.network.columns.status'),
      dataIndex: 'lastTest',
      key: 'status',
      ...resizableColumnProps('status'),
      render: (_value, profile) => {
        if (testingIds.has(profile.id)) {
          return (
            <div className={styles.statusCell}>
              <Spin size="small" />
              <span className={styles.statusMuted}>{t('settings.network.status.testing')}</span>
            </div>
          );
        }
        const lastTest = profile.lastTest ?? null;
        if (!lastTest) {
          return (
            <div className={styles.statusCell}>
              <span className={`${styles.statusDot} ${styles.statusDotIdle}`} aria-hidden="true" />
              <span className={styles.statusMuted}>{t('settings.network.status.untested')}</span>
            </div>
          );
        }
        if (lastTest.ok) {
          const latency = lastTest.latencyMs;
          const hasLatency = typeof latency === 'number' && Number.isFinite(latency);
          return (
            <div className={styles.statusCell}>
              <span className={`${styles.statusDot} ${styles.statusDotOk}`} aria-hidden="true" />
              <span className={styles.statusOk}>{t('settings.network.status.ok')}</span>
              {hasLatency ? (
                <span className={styles.latency}>
                  {t('settings.network.status.latency', { ms: Math.round(latency as number) })}
                </span>
              ) : null}
            </div>
          );
        }
        return (
          <div className={styles.statusCell}>
            <Tooltip title={lastTest.error || undefined}>
              <span className={styles.statusFailGroup}>
                <span className={`${styles.statusDot} ${styles.statusDotFail}`} aria-hidden="true" />
                <span className={styles.statusFail}>{t('settings.network.status.failed')}</span>
              </span>
            </Tooltip>
          </div>
        );
      },
    },
    {
      title: t('settings.network.columns.enabled'),
      dataIndex: 'enabled',
      key: 'enabled',
      ...resizableColumnProps('enabled'),
      render: (_value, profile) => (
        <AppSwitch
          size="sm"
          checked={profile.enabled}
          loading={togglingIds.has(profile.id)}
          onChange={(checked) => void handleToggleProfile(profile, checked)}
          ariaLabel={t('settings.network.actions.toggle')}
        />
      ),
    },
    {
      title: t('settings.network.columns.actions'),
      key: 'actions',
      ...resizableColumnProps('actions'),
      fixed: 'right',
      render: (_value, profile) => {
        const displayName = profile.name?.trim() || profile.id;
        const isRowTesting = testingIds.has(profile.id);
        const isRowDeleting = deletingId === profile.id;
        return (
          <div className={styles.actionButtons}>
            <Tooltip title={t('settings.network.actions.test')}>
              <button
                type="button"
                className={styles.iconActionButton}
                disabled={isRowTesting || batchTesting}
                onClick={() => void handleTestProfile(profile)}
                aria-label={`${t('settings.network.actions.test')} ${displayName}`}
              >
                {isRowTesting
                  ? <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                  : <Activity size={14} aria-hidden="true" />}
              </button>
            </Tooltip>
            <Tooltip title={t('settings.network.actions.edit')}>
              <button
                type="button"
                className={styles.iconActionButton}
                onClick={() => openEditEditor(profile)}
                aria-label={`${t('settings.network.actions.edit')} ${displayName}`}
              >
                <Pencil size={14} aria-hidden="true" />
              </button>
            </Tooltip>
            <Tooltip title={t('settings.network.actions.delete')}>
              <button
                type="button"
                className={`${styles.iconActionButton} ${styles.iconActionButtonDanger}`}
                disabled={isRowDeleting || Boolean(deletingId)}
                onClick={() => void handleDeleteProfile(profile)}
                aria-label={`${t('settings.network.actions.delete')} ${displayName}`}
              >
                {isRowDeleting
                  ? <Loader2 size={14} className={styles.spin} aria-hidden="true" />
                  : <Trash2 size={14} aria-hidden="true" />}
              </button>
            </Tooltip>
          </div>
        );
      },
    },
  ];

  const scrollX = computeResizableTableScrollX(
    NETWORK_PROXY_COLUMN_SCROLL_COLUMNS,
    columnWidths,
    NETWORK_PROXY_COLUMN_WIDTH_SPECS,
    NETWORK_PROXY_TABLE_MIN_SCROLL_X,
  );

  const defaultTestUrl = snapshot?.defaultTestUrl ?? '';
  const savedTestUrl = snapshot?.testUrl ?? '';
  const canResetTestUrl = Boolean(defaultTestUrl)
    && (savedTestUrl !== defaultTestUrl || testUrlDraft.trim() !== defaultTestUrl);
  const testUrlUnchanged = testUrlDraft.trim() === savedTestUrl;

  const emptyStateNode = profiles.length === 0 ? (
    <div className={styles.emptyState}>
      <span className={styles.emptyTitle}>{t('settings.network.list.empty')}</span>
      <span className={styles.emptyHint}>{t('settings.network.list.emptyHint')}</span>
      <Button type="primary" icon={<Plus size={14} aria-hidden="true" />} onClick={openCreateEditor}>
        {t('settings.network.list.add')}
      </Button>
    </div>
  ) : (
    <div className={styles.emptyState}>
      <span className={styles.emptyTitle}>{t('settings.network.list.filteredEmpty')}</span>
      <button
        type="button"
        className={styles.linkAction}
        onClick={() => {
          setSearchInput('');
          setProtocolFilter('all');
        }}
      >
        {t('settings.network.list.clearFilters')}
      </button>
    </div>
  );

  return (
    <div className={styles.root} aria-busy={loading}>
      {loading && !snapshot ? (
        <div className={styles.loadingState}>
          <Spin size="small" />
          <span>{t('settings.network.loading')}</span>
        </div>
      ) : loadError && !snapshot ? (
        <div className={styles.errorState}>
          <InlineNotice
            type="error"
            title={t('settings.network.list.loadFailed')}
            description={loadError}
            action={(
              <Button size="small" onClick={() => void loadSnapshot(true)}>
                {t('common.retry')}
              </Button>
            )}
          />
        </div>
      ) : (
        <>
          {loadError && snapshot ? (
            <InlineNotice
              type="warning"
              title={t('settings.network.list.loadFailed')}
              description={loadError}
              action={(
                <Button size="small" onClick={() => void loadSnapshot(false)}>
                  {t('common.retry')}
                </Button>
              )}
            />
          ) : null}

          <div className={styles.sectionHeading}>
            <h3 className={styles.sectionTitle}>{t('settings.network.global.title')}</h3>
            <span className={styles.sectionHint}>{t('settings.network.global.hint')}</span>
          </div>

          <div className={styles.globalForm}>
            {globalError ? (
              <InlineNotice
                type="error"
                title={t('settings.network.global.saveFailed', { error: globalError })}
              />
            ) : null}

            <div className={styles.formRow}>
              <span className={styles.formLabel}>{t('settings.network.global.modeLabel')}</span>
              <div className={styles.formControl}>
                <Select<GlobalProxySelectionMode>
                  value={selectedGlobalMode}
                  loading={globalSaving}
                  disabled={globalSaving}
                  onChange={handleGlobalModeChange}
                  options={globalModeOptions}
                  className={styles.modeSelect}
                />
              </div>
            </div>

            {selectedGlobalMode === 'profile' ? (
              <div className={styles.formRow}>
                <span className={styles.formLabel}>{t('settings.network.global.proxyLabel')}</span>
                <div className={styles.formControl}>
                  <Select<string>
                    value={activeProfileUsable ? activeProxyId ?? undefined : undefined}
                    loading={globalSaving}
                    disabled={globalSaving || enabledProfiles.length === 0}
                    onChange={(value) => void persistGlobalProxy('custom', value)}
                    placeholder={t('settings.network.global.proxyPlaceholder')}
                    options={enabledProfiles.map((profile) => ({
                      value: profile.id,
                      label: t('settings.network.global.proxyOption', {
                        name: profile.name?.trim() || profile.id,
                        protocol: profile.protocol.toUpperCase(),
                        address: formatProxyAddress(profile),
                      }),
                    }))}
                    popupMatchSelectWidth={false}
                    showSearch
                    filterOption={(input, option) => String(option?.label ?? '')
                      .toLowerCase()
                      .includes(input.toLowerCase())}
                    className={styles.proxySelect}
                  />
                </div>
              </div>
            ) : null}

            {selectedGlobalMode === 'profile' && enabledProfiles.length === 0 ? (
              <InlineNotice
                type="warning"
                title={t('settings.network.global.noEnabledProfiles')}
              />
            ) : null}
            {showActiveProfileWarning ? (
              <InlineNotice
                type="warning"
                title={t('settings.network.global.activeMissing')}
              />
            ) : null}
            {selectedGlobalMode === 'profile' && enabledProfiles.length > 0 && !activeProxyId ? (
              <span className={styles.inlineHint}>
                {t('settings.network.global.chooseProxyHint')}
              </span>
            ) : null}

            <div className={styles.formRow}>
              <span className={styles.formLabel}>
                {t('settings.network.global.testUrlLabel')}
              </span>
              <div className={styles.formControl}>
                <Input
                  value={testUrlDraft}
                  onChange={(event) => handleTestUrlInputChange(event.target.value)}
                  onPressEnter={() => void persistTestUrl(testUrlDraftRef.current)}
                  placeholder={defaultTestUrl || 'https://www.gstatic.com/generate_204'}
                  disabled={savingTestUrl}
                  className={styles.testUrlInput}
                  aria-label={t('settings.network.global.testUrlLabel')}
                />
                <Button
                  size="small"
                  loading={savingTestUrl}
                  disabled={savingTestUrl || testUrlUnchanged}
                  onClick={() => void persistTestUrl(testUrlDraftRef.current)}
                >
                  {t('common.save')}
                </Button>
                {canResetTestUrl ? (
                  <button
                    type="button"
                    className={styles.linkAction}
                    disabled={savingTestUrl}
                    onClick={handleResetTestUrl}
                  >
                    {t('settings.network.global.resetTestUrl')}
                  </button>
                ) : null}
              </div>
            </div>
            <span className={styles.inlineHint}>
              {t('settings.network.global.testUrlHint', { defaultUrl: defaultTestUrl || '—' })}
            </span>
          </div>

          <div className={styles.sectionDivider} role="separator" />

          <div className={styles.listHeader}>
            <div className={styles.listTitleGroup}>
              <h3 className={styles.sectionTitle}>{t('settings.network.list.title')}</h3>
              <span className={styles.sectionHint}>
                {t('settings.network.list.summary', {
                  total: profiles.length,
                  enabled: enabledProfiles.length,
                })}
              </span>
            </div>
          </div>

          <div className={styles.listToolbar}>
            <AppSearchInput
              value={searchInput}
              onChange={setSearchInput}
              placeholder={t('settings.network.list.searchPlaceholder')}
              clearLabel={t('common.clearSearch')}
              ariaLabel={t('settings.network.list.searchPlaceholder')}
              className={styles.searchInput}
            />
            <Select<'all' | ProxyProtocol>
              value={protocolFilter}
              onChange={setProtocolFilter}
              options={protocolFilterOptions}
              className={styles.protocolFilter}
              aria-label={t('settings.network.list.filterAll')}
            />
            <div className={styles.toolbarSpacer} />
            <Button
              icon={<Activity size={14} aria-hidden="true" />}
              loading={batchTesting}
              disabled={filteredProfiles.length === 0 || testingIds.size > 0}
              onClick={() => void handleTestAll()}
            >
              {batchTesting
                ? t('settings.network.list.testingAll')
                : t('settings.network.list.testAll')}
            </Button>
            <Button
              type="primary"
              icon={<Plus size={14} aria-hidden="true" />}
              onClick={openCreateEditor}
            >
              {t('settings.network.list.add')}
            </Button>
          </div>

          <div className={styles.proxyTableWrap}>
            <Table<ProxyProfile>
              columns={columns}
              dataSource={filteredProfiles}
              rowKey="id"
              size="small"
              tableLayout="fixed"
              components={tableComponents}
              pagination={false}
              scroll={{ x: scrollX }}
              locale={{ emptyText: emptyStateNode }}
              rowClassName={(profile) => (profile.enabled ? '' : styles.profileRowDisabled)}
            />
          </div>
        </>
      )}

      <ProxyProfileEditorModal
        open={editorOpen}
        profile={editingProfile}
        onClose={closeEditor}
        onSaved={handleProfileSaved}
      />
    </div>
  );
};

export default NetworkProxySettings;
