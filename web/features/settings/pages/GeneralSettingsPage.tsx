import React from 'react';
import { App, Typography, Button, Select, Space, message, Modal, Table, Input, Card, Divider, Checkbox, Tooltip } from '@/ui';
import type { ColumnsType, ColumnType } from '@/ui';
import {
  BookOpen,
  Bot as AgentIcon,
  Database as DatabaseIcon,
  FolderOpen,
  Globe,
  Info as AboutIcon,
  LayoutGrid as ModulesIcon,
  Puzzle,
  RefreshCw,
  Settings as GeneralIcon,
  Shield,
} from 'lucide-react';
import {
  EditOutlined,
  CloudUploadOutlined,
  CloudDownloadOutlined,
  GithubOutlined,
  SyncOutlined,
  DesktopOutlined,
  InfoCircleOutlined,
  CloudSyncOutlined,
  AppstoreOutlined,
  CloudServerOutlined,
  BulbOutlined,
  EyeOutlined,
  HolderOutlined,
  DragOutlined
} from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import { useNavigate } from 'react-router-dom';
import {
  DndContext,
  closestCenter,
  PointerSensor,
  useSensor,
  useSensors,
  type DragEndEvent,
} from '@dnd-kit/core';
import {
  SortableContext,
  rectSortingStrategy,
  useSortable,
  arrayMove,
} from '@dnd-kit/sortable';
import { CSS } from '@dnd-kit/utilities';
import { useAppStore, useSettingsStore } from '@/stores';
import { useRuntimeStore } from '@/stores/runtimeStore';
import { AdminAccountSection, PanelSecuritySection } from '@/features/auth';
import InlineNotice from '@/components/common/InlineNotice';
import { AppSwitch } from '@/components/common/AppSwitch';
import {
  computeResizableTableScrollX,
  ResizableTableHeaderCell,
  useResizableColumns,
  type ColumnWidthSpecs,
  type ResizableTableHeaderCellProps,
} from '@/components/common/TableColumnResize';
import { usePluginCustomTabs } from '@/features/coding/shared/plugins/usePluginCustomTabs';
import {
  getPluginPageTabKey,
  usePluginPages,
} from '@/features/coding/shared/plugins/usePluginPages';
import { getPluginsCustomPagePath } from '@/features/coding/plugins';
import { ManagementSegmented } from '@/features/coding/shared/management';
import { useThemeStore, type ThemeMode } from '@/stores/themeStore';
import { SYSTEM_LANGUAGE, languages, type LanguagePreference } from '@/i18n';
import { BackupSettingsModal, ControlApiSettingsCard, NetworkProxySettings, PluginRestoreConflictModal, RemoteBackupRestoreModal, type RemoteBackupSelection } from '../components';
import UpdateProgressModal from '@/components/common/UpdateProgressModal';
import MarkdownPreview from '@/components/common/MarkdownPreview';
import SettingsSplitLayout, { type SettingsSplitLayoutItem } from '@/components/layout/SettingsSplitLayout';
import LinuxRenderingSetting from '../components/LinuxRenderingSetting';
import FieldHelp from '@/components/common/FieldHelp';
import { platform } from '@tauri-apps/plugin-os';
import {
  backupDatabase,
  restoreDatabase,
  selectBackupFile,
  backupToWebDAV,
  restoreFromWebDAV,
  backupToRepository,
  listRepositoryBackups,
  restoreFromRepository,
  completePendingRestore,
  cancelPendingRestore,
  parsePluginConflictError,
  deleteRepositoryBackup,
  listWebDAVBackups,
  deleteWebDAVBackup,
  getBackupRepositorySettings,
  type RestoreResult,
  type PluginConflictErrorPayload,
  type PluginConflictItem,
  type PluginConflictPolicy,
  type BackupRepositoryConfigFE,
  openAppDataDir,
  getAppVersion,
  checkForUpdates,
  openGitHubPage,
  openExternalUrl,
  installUpdate,
  LATEST_RELEASE_URL,
  type UpdateInfo,
  type AppDataDirInfo,
  getAppDataDirInfo,
  setAppDataDirOverride,
  loadCachedModelsDevCatalog,
  getModelsDevCatalogStatus as fetchModelsDevCatalogStatus,
  refreshAllModelCatalogs,
  type ModelsDevCatalogStatus,
} from '@/services';
import {
  getModelsDevCatalogStatus as getCachedModelsDevCatalogStatus,
  getPresetModelsVersion,
  subscribePresetModels,
} from '@/constants/presetModels';
import { formatUpdateFailureReason } from '@/utils/updateFailureReason';
import {
  UPDATE_GITHUB_MIRROR_CUSTOM_VALUE,
  UPDATE_GITHUB_MIRROR_PRESETS,
  normalizeUpdateGithubMirror,
  resolveUpdateMirrorSelectValue,
} from '@/utils/updateGithubMirror';
import { restartApp } from '@/services/settingsApi';
import { isWebRuntime } from '@/platform/runtimeCapabilities';
import { DEFAULT_UI_ZOOM, getUiZoomSelectValues } from '@/utils/uiZoom';
import { triggerFileDownload } from '@/platform/web-shim/download';
import { usePluginAgentTabs } from '@/features/coding/shared/plugins/usePluginAgentTabs';
import {
  buildCodingTabOrder,
  isPluginPageTabKey,
  rebuildVisibleTabsAfterCodingReorder,
  rebuildVisibleTabsAfterCodingToggle,
} from '@/utils/codingTabOrder';
import {
  getRightToolbarOrder,
  mergeRightToolbarOrder,
  removeCollapsedTab,
  resolveRightToolbarOrder,
  toggleCollapsedTab,
} from '@/utils/toolbarCollapse';
import { listen } from '@tauri-apps/api/event';
import { open as openFolderDialog } from '@tauri-apps/plugin-dialog';
import {
  isSettingsSection,
  resolveSettingsSection,
  type SettingsSection,
} from '../utils/settingsSections';
import styles from './GeneralSettingsPage.module.less';

const { Text } = Typography;

export { SETTINGS_SECTIONS, isSettingsSection } from '../utils/settingsSections';
export type { SettingsSection } from '../utils/settingsSections';

type BackupTableColumnKey = 'storageType' | 'path' | 'username' | 'lastBackup';

interface BackupSummaryRow {
  key: string;
  storageType: string;
  path: string;
  username: string;
  lastBackup: string;
}

const BACKUP_COLUMN_WIDTHS_STORAGE_KEY = 'ai-toolbox:settings-backup-summary:column-widths';
const BACKUP_TABLE_MIN_SCROLL_X = 480;

const BACKUP_COLUMN_WIDTH_SPECS: ColumnWidthSpecs<BackupTableColumnKey> = {
  storageType: { minWidth: 80 },
  path: { minWidth: 100 },
  username: { minWidth: 80 },
  lastBackup: { minWidth: 96 },
};

const BACKUP_COLUMN_DEFAULT_WIDTHS: Record<BackupTableColumnKey, number> = {
  storageType: 160,
  path: 260,
  username: 160,
  lastBackup: 180,
};

const TOOL_LABEL_KEYS: Record<string, string> = {
  opencode: 'subModules.opencode',
  claude: 'subModules.claudecode',
  codex: 'subModules.codex',
  grok: 'subModules.grok',
  kimi: 'subModules.kimi',
  openclaw: 'subModules.openclaw',
  geminicli: 'subModules.geminicli',
  antigravity: 'subModules.antigravity',
  zcode: 'subModules.zcode',
  pi: 'subModules.pi',
  oh_my_pi: 'subModules.ohMyPi',
  omo_native: 'subModules.omoNative',
  claudedesktop: 'subModules.claudedesktop',
  claude_desktop: 'subModules.claudedesktop',
  hermes: 'subModules.hermes',
  dsh: 'subModules.dsh',
  workbuddy: 'subModules.workbuddy',
  codebuddy: 'subModules.codebuddy',
};

/** Built-in coding tabs rendered on the left row (order is the default order). */
const CODING_TABS = ['opencode', 'claudecode', 'claudedesktop', 'codex', 'grok', 'geminicli', 'zcode', 'kimi', 'openclaw', 'pi', 'oh_my_pi', 'omo_native', 'hermes', 'dsh', 'workbuddy', 'codebuddy'] as const;

/** Built-in plugin shortcuts toggleable from the left row (opt-in, off by default). */
const PLUGIN_SHORTCUT_TABS = ['pluginAccounts', 'pluginRoutes', 'pluginPersonas', 'pluginTasks'] as const;

/** Built-in gateway shortcuts toggleable from the left row (opt-in, off by default). */
const GATEWAY_SHORTCUT_TABS = ['gatewayStatistics', 'gatewayRequests'] as const;

/** Built-in left-row chips: coding CLIs plus plugin/gateway management shortcuts. */
const LEFT_TOGGLEABLE_TABS = [
  ...CODING_TABS,
  ...PLUGIN_SHORTCUT_TABS,
  ...GATEWAY_SHORTCUT_TABS,
] as const;

/** Local mutable holder so Modal.confirm content can toggle without reopening. */
const createSkipCliCustomRootsHolder = () => {
  const holder = { value: false };
  return holder;
};

const buildRestoreConfirmContent = (
  description: React.ReactNode,
  holder: { value: boolean },
  t: (key: string) => string
) => (
  <div>
    <div style={{ marginBottom: 12 }}>{description}</div>
    <Text type="secondary" style={{ display: 'block', fontSize: 12, marginBottom: 12 }}>
      {t('settings.backupSettings.hostLocalFieldsRestoreHint')}
    </Text>
    <Checkbox
      defaultChecked={false}
      onChange={(event) => {
        holder.value = event.target.checked;
      }}
    >
      <Space direction="vertical" size={0}>
        <span>{t('settings.backupSettings.skipCliCustomRoots')}</span>
        <Text type="secondary" style={{ fontSize: 12 }}>
          {t('settings.backupSettings.skipCliCustomRootsDesc')}
        </Text>
      </Space>
    </Checkbox>
  </div>
);

const buildRestoreSuccessContent = (
  restoreResult: RestoreResult,
  t: (key: string, options?: Record<string, unknown>) => string
) => (
  <div>
    <div>{t('settings.backupSettings.restoreSuccessReload')}</div>
    {restoreResult.willReapplyApplied ? (
      <div style={{ marginTop: 8 }}>
        <Text type="secondary">{t('settings.backupSettings.restoreWillReapply')}</Text>
      </div>
    ) : null}
    {restoreResult.pluginPreRestoreBackupPath ? (
      <div style={{ marginTop: 8 }}>
        <Text type="secondary" style={{ fontSize: 12, wordBreak: 'break-all' }}>
          {t('settings.backupSettings.pluginConflict.preRestoreBackupPath', {
            path: restoreResult.pluginPreRestoreBackupPath,
          })}
        </Text>
      </div>
    ) : null}
  </div>
);

const joinDirectoryPath = (directory: string, segment: string): string => {
  const trimmed = directory.trim().replace(/[\\/]+$/, '');
  if (!trimmed) {
    return segment;
  }
  const separator = trimmed.includes('\\') && !trimmed.includes('/') ? '\\' : '/';
  return `${trimmed}${separator}${segment}`;
};

/**
 * Default local backup folder for Docker/Web hosts when the user has not
 * configured one: `<data_dir>/backups`, derived from the loaded data-dir info
 * or the export staging directory when available. Empty means "let the backend
 * fall back to its own default".
 */
const resolveDefaultWebBackupDir = (
  dataDirInfo: AppDataDirInfo | null,
  exportStagingDir?: string | null,
): string => {
  const effectiveDataDir = dataDirInfo?.effective?.trim();
  if (effectiveDataDir) {
    return joinDirectoryPath(effectiveDataDir, 'backups');
  }
  const stagingDir = (exportStagingDir ?? '').trim();
  if (stagingDir) {
    const normalized = stagingDir.replace(/\\/g, '/').replace(/\/+$/, '');
    const dataDir = normalized.replace(/\/tmp\/exports$/i, '');
    if (dataDir && dataDir !== normalized) {
      return joinDirectoryPath(dataDir, 'backups');
    }
  }
  return '';
};

interface SortableTabChipProps {
  id: string;
  label: string;
  checked: boolean;
  onToggle: (checked: boolean) => void;
  reorderMode: boolean;
  /** Plugin-provided tab: always active, click navigates to Plugins instead of toggling. */
  isPlugin?: boolean;
  /** Explanation shown on hover; suppressed while dragging so it cannot cover the drop target. */
  tooltip?: string;
  onPluginClick?: () => void;
}

const SortableTabChip: React.FC<SortableTabChipProps> = ({
  id,
  label,
  checked,
  onToggle,
  reorderMode,
  isPlugin = false,
  tooltip,
  onPluginClick,
}) => {
  const {
    attributes,
    listeners,
    setNodeRef,
    transform,
    transition,
    isDragging,
  } = useSortable({ id, disabled: !reorderMode });

  const style: React.CSSProperties = {
    transform: CSS.Translate.toString(transform),
    transition,
    zIndex: isDragging ? 10 : undefined,
    opacity: isDragging ? 0.85 : 1,
  };

  return (
    <Tooltip title={tooltip} open={isDragging ? false : undefined}>
      <div
        ref={setNodeRef}
        style={style}
        className={`${styles.tabPill} ${checked ? styles.tabPillActive : styles.tabPillInactive}`}
        data-dragging={isDragging || undefined}
        onClick={() => {
          if (isPlugin) {
            onPluginClick?.();
            return;
          }
          onToggle(!checked);
        }}
      >
        {reorderMode && (
          <span className={styles.dragHandle} {...attributes} {...listeners} onClick={(e) => e.stopPropagation()}>
            <HolderOutlined />
          </span>
        )}
        <span>{label}</span>
        {isPlugin && <Puzzle size={11} className={styles.pluginChipIcon} aria-hidden="true" />}
      </div>
    </Tooltip>
  );
};

interface GeneralSettingsPageProps {
  activeSection: SettingsSection;
  onSectionChange: (section: SettingsSection) => void;
}

const GeneralSettingsPage: React.FC<GeneralSettingsPageProps> = ({
  activeSection,
  onSectionChange,
}) => {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const { modal } = App.useApp();
  const pluginAgentTabs = usePluginAgentTabs();
  const { languagePreference, setLanguage } = useAppStore();
  const { mode: themeMode, setMode: setThemeMode } = useThemeStore();
  const {
    backupType,
    localBackupPath,
    webdav,
    lastBackupTime,
    setLastBackupTime,
    launchOnStartup,
    minimizeToTrayOnClose,
    startMinimized,
    startLightweight,
    lightweightOnClose,
    keepComputerAwake,
    keepComputerAwakeUpdating,
    keepComputerAwakeError,
    setLaunchOnStartup,
    setMinimizeToTrayOnClose,
    setStartMinimized,
    setStartLightweight,
    setLightweightOnClose,
    setKeepComputerAwake,
    autoBackupEnabled,
    autoBackupIntervalDays,
    lastAutoBackupTime,
    autoCheckUpdate,
    setAutoCheckUpdate,
    receiveBetaUpdates,
    setReceiveBetaUpdates,
    updateGithubMirror,
    setUpdateGithubMirror,
    visibleTabs,
    setVisibleTabs,
    navLayout,
    setNavLayout,
    collapsedToolbarTabs,
    setCollapsedToolbarTabs,
    setToolbarTabVisibility,
    uiZoom,
    setUiZoom,
    rightToolbarOrder,
    setRightToolbarOrder,
  } = useSettingsStore();
  const { subTabs: pluginCustomSubTabs } = usePluginCustomTabs();
  const { pages: pluginPages, subTabs: pluginPageSubTabs } = usePluginPages();
  const { capabilities } = useRuntimeStore();

  const isWindows = React.useMemo(() => platform() === 'windows', []);
  const isLinux = React.useMemo(() => platform() === 'linux', []);

  const handleKeepComputerAwakeChange = (enabled: boolean) => {
    void setKeepComputerAwake(enabled).catch((error) => {
      // The store retains the error for the inline, accessible failure message.
      console.error('Failed to update keep-awake setting:', error);
    });
  };

  const [backupModalOpen, setBackupModalOpen] = React.useState(false);
  /** Which remote channel's backup list is open (null = closed). */
  const [remoteRestoreChannel, setRemoteRestoreChannel] = React.useState<
    'webdav' | 'repository' | null
  >(null);
  const [backupLoading, setBackupLoading] = React.useState(false);
  const [restoreLoading, setRestoreLoading] = React.useState(false);
  /** Pending restore stopped by the backend because local plugins are newer. */
  const [pluginConflict, setPluginConflict] = React.useState<{
    sessionToken: string;
    conflicts: PluginConflictItem[];
  } | null>(null);
  /** Which conflict action is in flight; every dialog button locks while non-null. */
  const [pluginConflictBusy, setPluginConflictBusy] = React.useState<
    PluginConflictPolicy | 'cancel' | null
  >(null);
  /** Stored repository connection (token never leaves the backend). */
  const [repositoryConfig, setRepositoryConfig] = React.useState<BackupRepositoryConfigFE>({
    platform: 'github',
    owner: '',
    repository: '',
    branch: 'main',
    directory: 'ai-toolbox',
  });

  const refreshRepositoryConfig = React.useCallback(() => {
    // Best-effort load for the settings summary; failure keeps current values.
    getBackupRepositorySettings()
      .then((view) => setRepositoryConfig(view.config))
      .catch((error) => console.error('Failed to load backup repository settings:', error));
  }, []);

  React.useEffect(() => {
    refreshRepositoryConfig();
  }, [refreshRepositoryConfig]);

  // Update GitHub mirror states
  const [mirrorSelectValue, setMirrorSelectValue] = React.useState<string>(() =>
    resolveUpdateMirrorSelectValue(updateGithubMirror),
  );
  const [customMirrorInput, setCustomMirrorInput] = React.useState<string>(() =>
    resolveUpdateMirrorSelectValue(updateGithubMirror) === UPDATE_GITHUB_MIRROR_CUSTOM_VALUE
      ? updateGithubMirror
      : '',
  );
  const [customMirrorError, setCustomMirrorError] = React.useState<string | null>(null);

  // Version and update states
  const [appVersion, setAppVersion] = React.useState<string>('');
  const [checkingUpdate, setCheckingUpdate] = React.useState(false);
  const [updateInfo, setUpdateInfo] = React.useState<UpdateInfo | null>(null);
  const [updateProgress, setUpdateProgress] = React.useState<number>(0);
  const [updateStatus, setUpdateStatus] = React.useState<string>('');
  const [updateSpeed, setUpdateSpeed] = React.useState<number>(0);
  const [updateDownloaded, setUpdateDownloaded] = React.useState<number>(0);
  const [updateTotal, setUpdateTotal] = React.useState<number>(0);
  const [updateModalOpen, setUpdateModalOpen] = React.useState(false);

  // Data directory (custom path override, issue #345)
  const [dataDirInfo, setDataDirInfo] = React.useState<AppDataDirInfo | null>(null);
  const [dataDirBusy, setDataDirBusy] = React.useState(false);
  const [dataDirError, setDataDirError] = React.useState<string | null>(null);
  const dataDirOperation = React.useRef(false);

  // models.dev catalog status (re-renders when the shared catalog updates)
  const [modelCatalogFallbackStatus, setModelCatalogFallbackStatus] =
    React.useState<ModelsDevCatalogStatus | null>(null);
  const [modelCatalogRefreshing, setModelCatalogRefreshing] = React.useState(false);
  React.useSyncExternalStore(
    subscribePresetModels,
    getPresetModelsVersion,
    getPresetModelsVersion,
  );
  const modelCatalogStatus = getCachedModelsDevCatalogStatus() ?? modelCatalogFallbackStatus;

  // Load app version on mount
  React.useEffect(() => {
    getAppVersion().then(setAppVersion).catch(console.error);
  }, []);

  // Load models.dev catalog status on mount (cached catalog first, then backend status)
  React.useEffect(() => {
    let disposed = false;
    const loadCatalogStatus = async () => {
      const payload = await loadCachedModelsDevCatalog();
      if (disposed) return;
      if (payload) {
        setModelCatalogFallbackStatus(payload.status);
        return;
      }
      try {
        const status = await fetchModelsDevCatalogStatus();
        if (!disposed) {
          setModelCatalogFallbackStatus(status);
        }
      } catch (error) {
        console.warn('Failed to load models.dev catalog status:', error);
      }
    };
    void loadCatalogStatus();
    return () => { disposed = true; };
  }, []);

  // Load data directory info on mount
  React.useEffect(() => {
    let disposed = false;
    getAppDataDirInfo()
      .then((info) => {
        if (!disposed) {
          setDataDirInfo(info);
          setDataDirError(null);
        }
      })
      .catch((error) => {
        console.error('Failed to load data dir info:', error);
        if (!disposed) setDataDirError(t('settings.dataDir.loadFailed'));
      });
    return () => { disposed = true; };
  }, [t]);

  // Auto check for updates on mount
  React.useEffect(() => {
    if (autoCheckUpdate && capabilities.supportsDesktopUpdater) {
      handleCheckUpdate(true);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Listen for update download progress
  React.useEffect(() => {
    const unlisten = listen<{
      status: string;
      progress: number;
      downloaded: number;
      total: number;
      speed: number;
    }>('update-download-progress', (event) => {
      const { status, progress, downloaded, total, speed } = event.payload;
      setUpdateStatus(status);
      setUpdateProgress(progress);
      setUpdateSpeed(speed);
      setUpdateDownloaded(downloaded);
      setUpdateTotal(total);
      // toast 由 AppInitializer (providers.tsx) 全局处理，此处仅更新进度状态
    });

    return () => {
      unlisten.then((fn) => fn()).catch(console.error);
    };
  }, [t]);

  // Listen for auto-backup completion to refresh lastAutoBackupTime
  React.useEffect(() => {
    const unlistenCompleted = listen<string>('auto-backup-completed', (event) => {
      useSettingsStore.getState().setLastAutoBackupTime(event.payload);
    });

    const unlistenFailed = listen<string>('auto-backup-failed', (event) => {
      message.error(`${t('settings.autoBackup.autoBackupFailed')}: ${event.payload}`);
    });

    return () => {
      unlistenCompleted.then((fn) => fn()).catch(console.error);
      unlistenFailed.then((fn) => fn()).catch(console.error);
    };
  }, [t]);

  // Sync update mirror UI state with store
  React.useEffect(() => {
    const nextSelect = resolveUpdateMirrorSelectValue(updateGithubMirror);
    setMirrorSelectValue(nextSelect);
    if (nextSelect === UPDATE_GITHUB_MIRROR_CUSTOM_VALUE) {
      setCustomMirrorInput(updateGithubMirror);
    }
    setCustomMirrorError(null);
  }, [updateGithubMirror]);

  const isCustomUpdateMirror = mirrorSelectValue === UPDATE_GITHUB_MIRROR_CUSTOM_VALUE;

  const updateMirrorOptions = React.useMemo(
    () => [
      { value: '', label: t('settings.about.updateMirrorDirect') },
      ...UPDATE_GITHUB_MIRROR_PRESETS.map((preset) => ({
        value: preset.value,
        label: preset.label,
      })),
      { value: UPDATE_GITHUB_MIRROR_CUSTOM_VALUE, label: t('settings.about.updateMirrorCustom') },
    ],
    [t],
  );

  const handleUpdateMirrorSelectChange = async (value: string) => {
    setCustomMirrorError(null);
    setMirrorSelectValue(value);
    if (value === UPDATE_GITHUB_MIRROR_CUSTOM_VALUE) {
      if (resolveUpdateMirrorSelectValue(updateGithubMirror) !== UPDATE_GITHUB_MIRROR_CUSTOM_VALUE) {
        setCustomMirrorInput('');
      }
      return;
    }
    await setUpdateGithubMirror(value);
  };

  const commitCustomUpdateMirror = async (): Promise<boolean> => {
    const normalized = normalizeUpdateGithubMirror(customMirrorInput);
    if (!normalized.ok) {
      setCustomMirrorError(
        normalized.error === 'insecureProtocol'
          ? t('settings.about.updateMirrorInvalidProtocol')
          : t('settings.about.updateMirrorInvalidUrl'),
      );
      return false;
    }

    setCustomMirrorError(null);
    setCustomMirrorInput(normalized.value);
    const nextSelect = resolveUpdateMirrorSelectValue(normalized.value);
    setMirrorSelectValue(nextSelect);
    if (normalized.value !== updateGithubMirror) {
      await setUpdateGithubMirror(normalized.value);
    }
    return true;
  };

  const handleCheckUpdate = async (silent = false) => {
    if (!capabilities.supportsDesktopUpdater) {
      return;
    }
    if (!silent && isCustomUpdateMirror) {
      const committed = await commitCustomUpdateMirror();
      if (!committed) {
        return;
      }
    }

    setCheckingUpdate(true);
    setUpdateInfo(null);
    try {
      const info = await checkForUpdates();
      setUpdateInfo(info);
      if (!silent) {
        if (info.hasUpdate && info.scoopInstall) {
          message.info(t('settings.about.scoopUpdateHint', { version: info.latestVersion }));
        } else if (info.hasUpdate && info.debInstall) {
          message.info(t('settings.about.debUpdateHint', { version: info.latestVersion }));
        } else if (info.hasUpdate) {
          message.info(t('settings.about.updateAvailable', { version: info.latestVersion }));
        } else {
          message.success(t('settings.about.latestVersion'));
        }
      }
    } catch (error) {
      console.error('Check update failed:', error);
      if (!silent) {
        const reason = formatUpdateFailureReason(error);
        message.error(
          reason ? `${t('settings.about.checkFailed')}: ${reason}` : t('settings.about.checkFailed'),
        );
      }
    } finally {
      setCheckingUpdate(false);
    }
  };

  const handleOpenGitHub = async () => {
    try {
      await openGitHubPage();
    } catch (error) {
      console.error('Failed to open GitHub:', error);
    }
  };

  const handleGoToDownload = async () => {
    // 如果有 signature 和 url，尝试自动更新
    if (updateInfo?.signature && updateInfo?.url) {
      // 打开更新进度模态框
      setUpdateModalOpen(true);
      setUpdateProgress(0);
      setUpdateStatus('started');
      setUpdateSpeed(0);
      setUpdateDownloaded(0);
      setUpdateTotal(0);

      try {
        await installUpdate();
        setUpdateModalOpen(false);
        // 更新安装成功后需要手动重启
        Modal.success({
          title: t('settings.about.updateComplete'),
          content: t('settings.about.updateCompleteRestart'),
          okText: t('common.restart'),
          onOk: () => {
            restartApp();
          },
        });
      } catch (error) {
        console.error('Failed to install update:', error);
        setUpdateModalOpen(false);

        // 安装失败：给出后端的具体原因，并指向下载页而不是 GitHub Actions
        const reason = formatUpdateFailureReason(error);
        Modal.error({
          title: t('settings.about.updateFailed'),
          content: (
            <div>
              <p>{t('settings.about.updateFailedMessage')}</p>
              {reason && (
                <p style={{ marginTop: 8, marginBottom: 0, wordBreak: 'break-word' }}>
                  <Text type="secondary">
                    {t('settings.about.updateFailedReason')}: {reason}
                  </Text>
                </p>
              )}
              <p style={{ marginTop: 8, marginBottom: 0 }}>
                <Typography.Link onClick={() => openExternalUrl(updateInfo.releaseUrl)}>
                  {t('settings.about.openDownloadPage')}
                </Typography.Link>
              </p>
            </div>
          ),
          okText: t('common.close'),
        });
      }
    } else if (updateInfo?.releaseUrl) {
      // 没有签名信息，打开外部下载链接
      try {
        await openExternalUrl(updateInfo.releaseUrl);
      } catch (error) {
        console.error('Failed to open release page:', error);
      }
    }
  };

  const handleOpenReleasePage = async () => {
    try {
      await openExternalUrl(updateInfo?.releaseUrl || LATEST_RELEASE_URL);
    } catch (error) {
      console.error('Failed to open release page:', error);
    }
  };

  // The store resolves and applies the language, so choosing "system" needs no
  // knowledge here of what the system locale currently resolves to.
  const handleLanguageChange = (value: LanguagePreference) => {
    setLanguage(value);
  };

  const formatBackupTime = (isoTime: string | null) => {
    if (!isoTime) return t('common.notSet');
    try {
      return new Date(isoTime).toLocaleString();
    } catch {
      return t('common.notSet');
    }
  };

  const formatModelCatalogTime = (isoTime: string | null) => {
    if (!isoTime) return t('settings.modelCatalog.neverSynced');
    const timestamp = Date.parse(isoTime);
    if (Number.isNaN(timestamp)) return t('settings.modelCatalog.neverSynced');
    return new Date(timestamp).toLocaleString();
  };

  const handleRefreshModelCatalogs = async () => {
    if (modelCatalogRefreshing) return;
    setModelCatalogRefreshing(true);
    try {
      const payload = await refreshAllModelCatalogs();
      setModelCatalogFallbackStatus(payload.status);
      message.success(
        t('settings.modelCatalog.refreshSuccess', {
          providerCount: payload.status.providerCount,
          modelCount: payload.status.modelCount,
        }),
      );
    } catch (error) {
      const reason = error instanceof Error
        ? error.message
        : typeof error === 'string'
          ? error
          : String(error);
      message.error(t('settings.modelCatalog.refreshFailed', { reason }));
    } finally {
      setModelCatalogRefreshing(false);
    }
  };

  const handleBackup = async () => {
    setBackupLoading(true);
    try {
      if (backupType === 'webdav') {
        // WebDAV backup
        if (!webdav.url) {
          message.warning(t('settings.backupSettings.noWebDAVConfigured'));
          return;
        }
        const uploadUrl = await backupToWebDAV(
          webdav.url,
          webdav.username,
          webdav.password,
          webdav.remotePath,
          webdav.hostLabel
        );
        const now = new Date().toISOString();
        await setLastBackupTime(now);
        message.success(t('settings.backupSettings.backupSuccess'));
        console.log('Backup uploaded to:', uploadUrl);
      } else if (backupType === 'repository') {
        // GitHub/Gitee repository backup
        if (!repositoryConfig.owner || !repositoryConfig.repository) {
          message.warning(t('settings.backupSettings.noRepositoryConfigured'));
          return;
        }
        const uploadedFilename = await backupToRepository();
        const now = new Date().toISOString();
        await setLastBackupTime(now);
        message.success(t('settings.backupSettings.backupSuccess'));
        console.log('Backup uploaded as:', uploadedFilename);
      } else {
        // Local backup
        const webRuntime = isWebRuntime();
        let backupDirectory = localBackupPath.trim();
        if (!backupDirectory && webRuntime) {
          let resolvedDataDirInfo = dataDirInfo;
          if (!resolvedDataDirInfo) {
            try {
              resolvedDataDirInfo = await getAppDataDirInfo();
              setDataDirInfo(resolvedDataDirInfo);
            } catch (error) {
              console.warn('Failed to resolve data directory for default backup folder:', error);
            }
          }
          backupDirectory = resolveDefaultWebBackupDir(
            resolvedDataDirInfo,
            capabilities.exportStagingDir,
          );
        }
        if (!backupDirectory && !webRuntime) {
          message.warning(t('settings.backupSettings.noPathConfigured'));
          return;
        }
        const filePath = await backupDatabase(backupDirectory);
        const now = new Date().toISOString();
        await setLastBackupTime(now);
        message.success(t('settings.backupSettings.backupSuccess'));
        if (webRuntime && filePath.trim()) {
          triggerFileDownload(filePath);
        }
        console.log('Backup saved to:', filePath);
      }
    } catch (error) {
      console.error('Backup failed:', error);

      // Parse error if it's JSON
      let errorMessage = t('settings.backupSettings.backupFailed');
      try {
        const errorObj = JSON.parse(String(error));
        if (errorObj.suggestion) {
          errorMessage = `${t('settings.backupSettings.backupFailed')}: ${t(errorObj.suggestion)}`;
        }
      } catch {
        errorMessage = `${t('settings.backupSettings.backupFailed')}: ${String(error)}`;
      }

      message.error(errorMessage);
    } finally {
      setBackupLoading(false);
    }
  };

  const parseRestoreError = (error: unknown): {
    type?: string;
    message: string;
    conflict?: PluginConflictErrorPayload;
  } => {
    const fallback = t('settings.backupSettings.restoreFailed');
    const conflict = parsePluginConflictError(error);
    if (conflict) {
      const messageText = conflict.suggestion
        ? `${fallback}: ${t(conflict.suggestion)}`
        : `${fallback}: ${conflict.message || String(error)}`;
      return { type: conflict.type, message: messageText, conflict };
    }

    try {
      const errorObj = JSON.parse(String(error));
      const messageText = errorObj.suggestion
        ? `${fallback}: ${t(errorObj.suggestion)}`
        : `${fallback}: ${String(error)}`;
      return { type: errorObj.type, message: messageText };
    } catch {
      return { message: `${fallback}: ${String(error)}` };
    }
  };

  const isPasswordError = (type?: string) =>
    type === 'passwordRequired' || type === 'passwordWrong';

  /**
   * Ask for the one-shot decryption password and retry the same restore selection.
   * Cancel keeps the dialog closed and guarantees zero restore writes.
   */
  const promptRestorePassword = (
    onSubmit: (password: string) => void,
    wrongAttempt: boolean,
  ) => {
    let passwordValue = '';
    Modal.confirm({
      title: t('settings.backupSettings.encryption.passwordPromptTitle'),
      content: (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
          {wrongAttempt && (
            <Typography.Text type="danger" style={{ fontSize: 12 }}>
              {t('settings.backupSettings.encryption.errors.passwordWrong')}
            </Typography.Text>
          )}
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            {t('settings.backupSettings.encryption.passwordPromptDesc')}
          </Typography.Text>
          <Input.Password
            autoFocus
            onChange={(event) => {
              passwordValue = event.target.value;
            }}
          />
        </div>
      ),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      onOk: () => {
        if (!passwordValue) {
          message.warning(t('settings.backupSettings.encryption.passwordRequiredPrompt'));
          return Promise.reject();
        }
        onSubmit(passwordValue);
      },
    });
  };

  const executeRestore = async (
    restoreFn: (restorePassword?: string) => Promise<RestoreResult>,
    description: string,
    skipCliCustomRootsHolder: { value: boolean },
    restorePassword?: string,
  ) => {
    setRestoreLoading(true);
    try {
      const restoreResult = await restoreFn(restorePassword);
      showRestoreSuccess(restoreResult);
    } catch (error) {
      const parsed = parseRestoreError(error);
      if (parsed.conflict) {
        // The backend kept the restore staged: choose a policy to resume or cancel.
        setPluginConflict({
          sessionToken: parsed.conflict.sessionToken,
          conflicts: parsed.conflict.conflicts,
        });
        setPluginConflictBusy(null);
        return;
      }
      if (isPasswordError(parsed.type)) {
        // Nothing has been written yet: ask for the password and retry the same file.
        promptRestorePassword(
          (password) => {
            void executeRestore(restoreFn, description, skipCliCustomRootsHolder, password);
          },
          parsed.type === 'passwordWrong',
        );
        return;
      }
      console.error('Restore failed:', error);
      message.error(parsed.message);
    } finally {
      setRestoreLoading(false);
    }
  };

  const handleRestore = async () => {
    if (backupType === 'webdav') {
      // Show WebDAV file selection modal
      if (!webdav.url) {
        message.warning(t('settings.backupSettings.noWebDAVConfigured'));
        return;
      }
      setRemoteRestoreChannel('webdav');
      return;
    }

    if (backupType === 'repository') {
      // Show repository file selection modal
      if (!repositoryConfig.owner || !repositoryConfig.repository) {
        message.warning(t('settings.backupSettings.noRepositoryConfigured'));
        return;
      }
      setRemoteRestoreChannel('repository');
      return;
    }

    // Local file selection
    setRestoreLoading(true);
    try {
      const zipFilePath = await selectBackupFile();
      if (!zipFilePath) {
        setRestoreLoading(false);
        return;
      }

      const skipCliCustomRootsHolder = createSkipCliCustomRootsHolder();
      Modal.confirm({
        title: t('settings.backupSettings.confirmRestore'),
        content: buildRestoreConfirmContent(
          t('settings.backupSettings.confirmRestoreDesc'),
          skipCliCustomRootsHolder,
          t
        ),
        okText: t('common.confirm'),
        cancelText: t('common.cancel'),
        onOk: () => {
          void executeRestore(
            (restorePassword) =>
              restoreDatabase(zipFilePath, {
                skipCliCustomRoots: skipCliCustomRootsHolder.value,
                restorePassword,
              }),
            t('settings.backupSettings.confirmRestoreDesc'),
            skipCliCustomRootsHolder,
          );
        },
      });
    } catch (error) {
      console.error('Restore failed:', error);
      message.error(t('settings.backupSettings.restoreFailed'));
    } finally {
      setRestoreLoading(false);
    }
  };

  /** Shared success dialog: plugin-conflict resolution must end here too. */
  const showRestoreSuccess = (restoreResult: RestoreResult) => {
    Modal.info({
      title: t('settings.backupSettings.restoreSuccess'),
      content: buildRestoreSuccessContent(restoreResult, t),
      okText: t('common.restart'),
      closable: false,
      maskClosable: false,
      keyboard: false,
      onOk: () => {
        restartApp();
      },
    });
    showRestoreWarnings(restoreResult);
  };

  const showRestoreWarnings = (result: RestoreResult) => {
    const pathWarnings = result.warnings ?? [];
    const pluginWarnings = result.pluginWarnings ?? [];
    if (pathWarnings.length === 0 && pluginWarnings.length === 0) {
      return;
    }

    Modal.warning({
      title: pathWarnings.length > 0
        ? t('settings.backupSettings.restorePathFallbackTitle')
        : t('settings.backupSettings.pluginConflict.restoreWarningsTitle'),
      content: (
        <div>
          {pathWarnings.map((warning) => (
            <div key={`${warning.tool}-${warning.originalPath}`}>
              {t('settings.backupSettings.restorePathFallbackLine', {
                tool: t(TOOL_LABEL_KEYS[warning.tool] || warning.tool),
                originalPath: warning.originalPath,
                fallbackPath: warning.fallbackPath,
              })}
            </div>
          ))}
          {pluginWarnings.length > 0 && (
            <div style={{ marginTop: pathWarnings.length > 0 ? 12 : 0 }}>
              {pathWarnings.length > 0 && (
                <div style={{ fontWeight: 600, marginBottom: 4 }}>
                  {t('settings.backupSettings.pluginConflict.restoreWarningsTitle')}
                </div>
              )}
              {pluginWarnings.map((warning, index) => (
                <div key={`${index}-${warning}`}>{warning}</div>
              ))}
            </div>
          )}
        </div>
      ),
      okText: t('common.confirm'),
    });
  };

  /**
   * Abandon the pending restore session. The dialog closes even if the backend
   * request fails — the session then expires on its own and no restore writes
   * have happened either way.
   */
  const handleCancelPluginConflict = async () => {
    if (!pluginConflict || pluginConflictBusy !== null) {
      return;
    }
    const sessionToken = pluginConflict.sessionToken;
    setPluginConflictBusy('cancel');
    try {
      await cancelPendingRestore(sessionToken);
    } catch (error) {
      console.warn('Failed to cancel pending restore:', error);
    } finally {
      setPluginConflictBusy(null);
      setPluginConflict(null);
    }
  };

  /** Resume the staged restore under the chosen conflict policy. */
  const handleResolvePluginConflict = async (
    policy: Exclude<PluginConflictPolicy, 'ask'>,
  ) => {
    if (!pluginConflict || pluginConflictBusy !== null) {
      return;
    }
    const sessionToken = pluginConflict.sessionToken;
    setPluginConflictBusy(policy);
    setRestoreLoading(true);
    try {
      const restoreResult = await completePendingRestore(sessionToken, policy);
      setPluginConflict(null);
      showRestoreSuccess(restoreResult);
    } catch (error) {
      // `complete_pending_restore` consumes the session even when it fails
      // (the staged archive is removed). Keeping the dialog open would leave
      // the user retrying a dead token, so close it and let them restart.
      setPluginConflict(null);
      console.error('Failed to complete pending restore:', error);
      message.error(parseRestoreError(error).message);
    } finally {
      setPluginConflictBusy(null);
      setRestoreLoading(false);
    }
  };

  const handleListWebDAVBackups = () =>
    listWebDAVBackups(webdav.url, webdav.username, webdav.password, webdav.remotePath);

  const handleDeleteWebDAVBackup = (file: { filename: string }) =>
    deleteWebDAVBackup(webdav.url, webdav.username, webdav.password, webdav.remotePath, file.filename);

  const handleListRepositoryBackups = () => listRepositoryBackups();

  const handleDeleteRepositoryBackup = (file: { filename: string; sha?: string }) =>
    deleteRepositoryBackup(file.filename, file.sha ?? '');

  const handleRemoteRestoreSelect = (selection: RemoteBackupSelection) => {
    const channel = remoteRestoreChannel;
    if (!channel) {
      return;
    }
    const file = selection.file;
    const restoreDescription =
      channel === 'webdav'
        ? file.matchType === 'current'
          ? t('settings.backupSettings.confirmRestoreCurrentHost', {
              hostLabel: file.hostLabel || webdav.hostLabel,
            })
          : file.matchType === 'other'
            ? t('settings.backupSettings.confirmRestoreOtherHost', {
                hostLabel: file.hostLabel || t('settings.backupSettings.unknownHostLabel'),
              })
            : t('settings.backupSettings.confirmRestoreDesc')
        : t('settings.backupSettings.confirmRestoreDesc');

    const skipCliCustomRootsHolder = createSkipCliCustomRootsHolder();
    Modal.confirm({
      title: t('settings.backupSettings.confirmRestore'),
      content: buildRestoreConfirmContent(restoreDescription, skipCliCustomRootsHolder, t),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      onOk: () => {
        void executeRestore(
          (restorePassword) => {
            if (channel === 'webdav') {
              return restoreFromWebDAV(
                webdav.url,
                webdav.username,
                webdav.password,
                webdav.remotePath,
                file.filename,
                { skipCliCustomRoots: skipCliCustomRootsHolder.value, restorePassword }
              );
            }
            return restoreFromRepository(file.filename, file.sha ?? '', {
              skipCliCustomRoots: skipCliCustomRootsHolder.value,
              restorePassword,
            });
          },
          restoreDescription,
          skipCliCustomRootsHolder,
        );
      },
    });
  };

  const handleOpenDataDir = async () => {
    if (!capabilities.supportsLocalFolderReveal) {
      return;
    }
    try {
      await openAppDataDir();
    } catch (error) {
      console.error('Failed to open data directory:', error);
      message.error(t('settings.openDataDirFailed'));
    }
  };

  const promptRestart = () => {
    const restartDialog = modal.confirm({
      title: t('common.restart'),
      content: t('settings.dataDir.restartPrompt'),
      okText: t('common.restart'),
      cancelText: t('settings.dataDir.restartLater'),
      onOk: async () => {
        try {
          await restartApp();
        } catch (error) {
          const errorMessage = t('settings.dataDir.restartFailed', { error: String(error) });
          setDataDirError(errorMessage);
          restartDialog.update({ content: errorMessage });
          throw error;
        }
      },
    });
  };

  const handleDataDirChange = async (action: 'select' | 'reset' | 'cancel' = 'select') => {
    if (dataDirOperation.current) return;
    dataDirOperation.current = true;
    setDataDirBusy(true);
    setDataDirError(null);
    try {
      let selected = action === 'cancel' && dataDirInfo?.is_custom ? dataDirInfo.effective : null;
      if (action === 'select') {
        const result = await openFolderDialog({
          title: t('settings.dataDir.selectFolder'),
          defaultPath: dataDirInfo?.next_start,
          multiple: false,
          directory: true,
        });
        if (typeof result !== 'string') return;
        selected = result;
      }
      const info = await setAppDataDirOverride(selected);
      setDataDirInfo(info);
      if (info.restart_required) promptRestart();
    } catch (error) {
      console.error('Failed to set data directory:', error);
      setDataDirError(t('settings.dataDir.saveFailed', { error: String(error) }));
    } finally {
      dataDirOperation.current = false;
      setDataDirBusy(false);
    }
  };

  // Backup settings table data
  const {
    columnWidths: backupColumnWidths,
    resizingKey: resizingBackupColumn,
    startResize: startBackupColumnResize,
    resetColumnWidth: resetBackupColumnWidth,
  } = useResizableColumns({
    storageKey: BACKUP_COLUMN_WIDTHS_STORAGE_KEY,
    specs: BACKUP_COLUMN_WIDTH_SPECS,
  });
  const backupTableComponents = React.useMemo(
    () => ({ header: { cell: ResizableTableHeaderCell } }),
    [],
  );

  const backupColumnProps = (
    columnKey: BackupTableColumnKey,
  ): Pick<ColumnType<BackupSummaryRow>, 'width' | 'onHeaderCell'> => ({
    width: backupColumnWidths[columnKey],
    onHeaderCell: () => ({
      resizable: true,
      resizing: resizingBackupColumn === columnKey,
      onResizeStart: (event: React.PointerEvent<HTMLSpanElement>) =>
        startBackupColumnResize(columnKey, event, BACKUP_COLUMN_DEFAULT_WIDTHS[columnKey]),
      onResizeReset: () => resetBackupColumnWidth(columnKey),
    } as ResizableTableHeaderCellProps),
  });

  const backupColumns: ColumnsType<BackupSummaryRow> = [
    {
      title: t('settings.backupSettings.storageType'),
      dataIndex: 'storageType',
      key: 'storageType',
      ...backupColumnProps('storageType'),
    },
    {
      title: t('settings.backupSettings.backupTarget'),
      dataIndex: 'path',
      key: 'path',
      ...backupColumnProps('path'),
    },
    ...(backupType === 'webdav'
      ? [{
          title: t('settings.webdav.username'),
          dataIndex: 'username',
          key: 'username',
          ...backupColumnProps('username'),
        }]
      : []),
    {
      title: t('settings.lastBackup'),
      dataIndex: 'lastBackup',
      key: 'lastBackup',
      ...backupColumnProps('lastBackup'),
    },
  ];

  const visibleBackupColumnKeys: BackupTableColumnKey[] = backupType === 'webdav'
    ? ['storageType', 'path', 'username', 'lastBackup']
    : ['storageType', 'path', 'lastBackup'];
  const backupScrollX = computeResizableTableScrollX(
    visibleBackupColumnKeys.map((key) => ({
      key,
      defaultWidth: BACKUP_COLUMN_DEFAULT_WIDTHS[key],
    })),
    backupColumnWidths,
    BACKUP_COLUMN_WIDTH_SPECS,
    BACKUP_TABLE_MIN_SCROLL_X,
  );

  const storageTypeLabel =
    backupType === 'local'
      ? t('settings.backupSettings.local')
      : backupType === 'webdav'
        ? t('settings.backupSettings.webdav')
        : t('settings.backupSettings.repositoryChannel');
  const storageTarget =
    backupType === 'local'
      ? localBackupPath || t('common.notSet')
      : backupType === 'webdav'
        ? webdav.url || t('common.notSet')
        : repositoryConfig.owner && repositoryConfig.repository
          ? `${repositoryConfig.owner}/${repositoryConfig.repository} (${repositoryConfig.platform})`
          : t('common.notSet');

  const backupData: BackupSummaryRow[] = [
    {
      key: '1',
      storageType: storageTypeLabel,
      path: storageTarget,
      username: webdav.username || t('common.notSet'),
      lastBackup: formatBackupTime(lastBackupTime),
    },
  ];

  const CardTitle = ({ icon, title }: { icon: React.ReactNode, title: string }) => (
    <div className={styles.cardTitle}>
      {icon}
      <span>{title}</span>
    </div>
  );

  const SectionTitle = ({ icon, title, extra }: { icon: React.ReactNode, title: string, extra?: React.ReactNode }) => (
    <div className={styles.sectionTitle}>
      <div className={styles.titleLeft}>
        {icon}
        <span>{title}</span>
      </div>
      {extra}
    </div>
  );

  // The right-side row follows the user's saved drag order, falling back to the
  // platform default; the collapse row reuses the same resolved order. The
  // browser entry is opt-in and absent from the backend default `visible_tabs`,
  // so a fresh install shows no browser tab.
  const defaultRightTabs = React.useMemo(() => getRightToolbarOrder(isWindows), [isWindows]);
  const orderedRightTabs = React.useMemo(
    () => resolveRightToolbarOrder(isWindows, rightToolbarOrder),
    [isWindows, rightToolbarOrder],
  );
  const visibleRightTabs = orderedRightTabs.filter((key) => visibleTabs.includes(key));
  const supportedRightTabs = orderedRightTabs.filter((key) => {
    if (key === 'wsl') return capabilities.supportsWsl;
    if (key === 'miniBrowser') return capabilities.supportsMiniBrowser;
    return true;
  });
  const supportedVisibleRightTabs = visibleRightTabs.filter((key) =>
    supportedRightTabs.includes(key));

  const [reorderMode, setReorderMode] = React.useState(false);

  // Every plugin tab is runtime-declared and locked as always-on in this card:
  // CLI agent tabs (`agent:*`) and custom workbench tabs (`tab:*`) both follow
  // their package's enabled switch, never this card's chips. Plugin pages
  // (`page:*`) only join this row when they are pinned to the top bar.
  const pinnedPluginPageTabs = React.useMemo(
    () => pluginPageSubTabs.filter((tab) => visibleTabs.includes(tab.key)),
    [pluginPageSubTabs, visibleTabs],
  );
  const pluginTabLabelByKey = React.useMemo(() => {
    const labels = new Map<string, string>();
    for (const pluginTab of pluginAgentTabs) {
      labels.set(pluginTab.key, pluginTab.label);
    }
    for (const customTab of pluginCustomSubTabs) {
      labels.set(customTab.key, customTab.label ?? customTab.key);
    }
    for (const pageTab of pinnedPluginPageTabs) {
      labels.set(pageTab.key, pageTab.label ?? pageTab.key);
    }
    return labels;
  }, [pinnedPluginPageTabs, pluginAgentTabs, pluginCustomSubTabs]);
  const pluginPagePathByKey = React.useMemo(() => {
    const paths = new Map<string, string>();
    for (const page of pluginPages) {
      paths.set(
        getPluginPageTabKey(page),
        getPluginsCustomPagePath(page.pluginId, page.pageId),
      );
    }
    return paths;
  }, [pluginPages]);
  const activePluginTabKeys = React.useMemo(
    () => [...pluginTabLabelByKey.keys()],
    [pluginTabLabelByKey],
  );

  // Full coding tab order: all built-in tabs plus active plugin tabs. Visible
  // ones keep their order from visibleTabs; hidden built-in tabs stay in their
  // original relative position. Active plugin tabs absent from visibleTabs are
  // appended and only get a persisted slot once the user drags them.
  const [codingTabOrder, setCodingTabOrder] = React.useState<string[]>(() =>
    buildCodingTabOrder(LEFT_TOGGLEABLE_TABS, activePluginTabKeys, visibleTabs),
  );

  // Keep the chip order in sync while the page is kept alive: plugin tabs can be
  // enabled/disabled in Plugins, and toggling or dragging must not jump chips.
  React.useEffect(() => {
    setCodingTabOrder((previousOrder) =>
      buildCodingTabOrder(
        LEFT_TOGGLEABLE_TABS,
        activePluginTabKeys,
        visibleTabs,
        previousOrder,
      ),
    );
  }, [activePluginTabKeys, visibleTabs]);

  const sensors = useSensors(
    useSensor(PointerSensor, { activationConstraint: { distance: 5 } })
  );

  const handleDragEnd = (event: DragEndEvent) => {
    const { active, over } = event;
    if (!over || active.id === over.id) return;
    const oldIndex = codingTabOrder.indexOf(active.id as string);
    const newIndex = codingTabOrder.indexOf(over.id as string);
    if (oldIndex === -1 || newIndex === -1) return;
    const newOrder = arrayMove(codingTabOrder, oldIndex, newIndex);
    setCodingTabOrder(newOrder);
    setVisibleTabs(
      rebuildVisibleTabsAfterCodingReorder(
        newOrder,
        visibleTabs,
        LEFT_TOGGLEABLE_TABS,
        activePluginTabKeys,
        defaultRightTabs,
      ),
    );
  };

  const handleCodingTabToggle = (key: string, checked: boolean) => {
    setVisibleTabs(
      rebuildVisibleTabsAfterCodingToggle(
        codingTabOrder,
        visibleTabs,
        key,
        checked,
        LEFT_TOGGLEABLE_TABS,
        activePluginTabKeys,
        defaultRightTabs,
      ),
    );
  };

  const handleRightDragEnd = (event: DragEndEvent) => {
    const { active, over } = event;
    if (!over || active.id === over.id) return;
    const oldIndex = orderedRightTabs.indexOf(active.id as string);
    const newIndex = orderedRightTabs.indexOf(over.id as string);
    if (oldIndex === -1 || newIndex === -1) return;
    const newOrder = arrayMove(orderedRightTabs, oldIndex, newIndex);
    // The store sets optimistically, so the chip row settles immediately on drop.
    setRightToolbarOrder(mergeRightToolbarOrder(newOrder, rightToolbarOrder, isWindows));
  };

  // Plugin tabs cannot be hidden here: their visibility follows the plugin's
  // enabled switch. Send the user to Plugins instead, but never rewrite
  // `visibleTabs` for the right-side Plugins entry on their behalf.
  const handlePluginChipClick = () => {
    if (visibleTabs.includes('plugins')) {
      navigate('/plugins');
      return;
    }
    message.info(t('settings.tabVisibility.pluginsEntryHiddenHint'));
  };

  // Pinned plugin page chips open the plugin center page directly so the
  // header's "show in top bar" switch is visible; when the right-side Plugins
  // entry is hidden, warn instead of letting the route guard redirect away.
  const handlePluginPageChipClick = (key: string) => {
    if (!visibleTabs.includes('plugins')) {
      message.info(t('settings.tabVisibility.pluginsEntryHiddenHint'));
      return;
    }
    const pagePath = pluginPagePathByKey.get(key);
    if (pagePath) {
      navigate(pagePath);
    }
  };

  const handleOtherTabToggle = (key: string, checked: boolean) => {
    if (checked) {
      setVisibleTabs([...visibleTabs, key]);
      return;
    }

    const nextVisible = visibleTabs.filter((visibleKey) => visibleKey !== key);
    if (collapsedToolbarTabs.includes(key)) {
      // Hiding a collapsed entry must drop its collapsed mark in the same save;
      // two concurrent full settings writes could overwrite each other.
      setToolbarTabVisibility(nextVisible, removeCollapsedTab(collapsedToolbarTabs, key));
    } else {
      setVisibleTabs(nextVisible);
    }
  };

  const settingNavItems: SettingsSplitLayoutItem[] = [
    { key: 'general', label: t('settings.nav.general'), icon: <GeneralIcon size={16} /> },
    ...(capabilities.runtimeMode === 'server'
      ? [{ key: 'security', label: t('settings.nav.security'), icon: <Shield size={16} /> }]
      : []),
    { key: 'modules', label: t('settings.nav.modules'), icon: <ModulesIcon size={16} /> },
    { key: 'agent', label: t('settings.nav.agent'), icon: <AgentIcon size={16} /> },
    { key: 'network', label: t('settings.nav.network'), icon: <Globe size={16} /> },
    { key: 'data', label: t('settings.nav.data'), icon: <DatabaseIcon size={16} /> },
    { key: 'about', label: t('settings.nav.about'), icon: <AboutIcon size={16} /> },
  ];

  const generalSection = (
    <Card
      title={<CardTitle icon={<AppstoreOutlined style={{ color: '#1890ff' }} />} title={t('settings.cards.general')} />}
      className={styles.card}
    >
      {/* Appearance (Language + Theme) */}
      <SectionTitle icon={<BulbOutlined style={{ color: '#faad14' }} />} title={t('settings.cards.appearance')} />
      <div style={{ display: 'flex', flexDirection: 'column', gap: 16, marginBottom: 16 }}>
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
          <Text>{t('settings.currentLanguage')}:</Text>
          <Select
            value={languagePreference}
            onChange={handleLanguageChange}
            options={[
              { value: SYSTEM_LANGUAGE, label: t('settings.languageSystemDefault') },
              ...languages.map((lang) => ({
                value: lang.value,
                label: lang.label,
              })),
            ]}
            style={{ width: 160 }}
          />
        </div>
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
          <Text>{t('settings.currentTheme')}:</Text>
          <Select
            value={themeMode}
            onChange={(value: ThemeMode) => setThemeMode(value)}
            options={[
              { value: 'light', label: t('theme.light') },
              { value: 'dark', label: t('theme.dark') },
              { value: 'system', label: t('theme.system') },
            ]}
            style={{ width: 160 }}
          />
        </div>
        {capabilities.supportsWindowZoom && (
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
            <Text>{t('settings.uiZoom')}:</Text>
            <Select
              value={uiZoom}
              onChange={(value: number) => {
                void setUiZoom(value).catch((error) => {
                  console.error('Failed to save interface zoom:', error);
                  message.error(t('settings.uiZoomSaveFailed'));
                });
              }}
              options={getUiZoomSelectValues(uiZoom).map((value) => ({
                value,
                label: value === DEFAULT_UI_ZOOM
                  ? t('settings.uiZoomDefault')
                  : `${value}%`,
              }))}
              style={{ width: 160 }}
            />
          </div>
        )}
        {isLinux && capabilities.runtimeMode === 'desktop' && <LinuxRenderingSetting />}
      </div>

      {(capabilities.supportsAutoLaunch || capabilities.supportsTray || capabilities.supportsKeepAwake) && (
        <>
          <Divider />

          {/* Window Settings */}
          <SectionTitle icon={<DesktopOutlined style={{ color: '#13c2c2' }} />} title={t('settings.cards.window')} />
          <div style={{ display: 'flex', flexDirection: 'column', gap: 12, marginBottom: 16 }}>
            {capabilities.supportsAutoLaunch && (
              <>
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                  <Text>{t('settings.window.launchOnStartup')}</Text>
                  <AppSwitch
                    checked={launchOnStartup}
                    ariaLabel={t('settings.window.launchOnStartup')}
                    onChange={setLaunchOnStartup}
                  />
                </div>
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                  <Text>{t('settings.window.startMinimized')}</Text>
                  <AppSwitch
                    checked={startMinimized}
                    disabled={!launchOnStartup}
                    ariaLabel={t('settings.window.startMinimized')}
                    onChange={setStartMinimized}
                  />
                </div>
              </>
            )}
            {capabilities.supportsTray && (
              <>
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                  <Text>{t('settings.window.startLightweight')}</Text>
                  <AppSwitch
                    checked={startLightweight}
                    ariaLabel={t('settings.window.startLightweight')}
                    onChange={setStartLightweight}
                  />
                </div>
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                  <Text>{t('settings.window.minimizeToTrayOnClose')}</Text>
                  <AppSwitch
                    checked={minimizeToTrayOnClose}
                    ariaLabel={t('settings.window.minimizeToTrayOnClose')}
                    onChange={setMinimizeToTrayOnClose}
                  />
                </div>
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                  <Text>{t('settings.window.lightweightOnClose')}</Text>
                  <AppSwitch
                    checked={lightweightOnClose}
                    disabled={!minimizeToTrayOnClose}
                    ariaLabel={t('settings.window.lightweightOnClose')}
                    onChange={setLightweightOnClose}
                  />
                </div>
              </>
            )}
            {capabilities.supportsKeepAwake && (
              <div className={styles.keepAwakeRow}>
                <div className={styles.keepAwakeContent}>
                  <Text>{t('settings.window.keepComputerAwake')}</Text>
                  <Text type="secondary" className={styles.keepAwakeHint}>
                    {t('settings.window.keepComputerAwakeDesc')}
                  </Text>
                  {keepComputerAwakeError && (
                    <Text type="danger" className={styles.keepAwakeHint} role="alert" id="keep-awake-error">
                      {t('settings.window.keepComputerAwakeFailed', { error: keepComputerAwakeError })}
                    </Text>
                  )}
                </div>
                <AppSwitch
                  checked={keepComputerAwake}
                  loading={keepComputerAwakeUpdating}
                  disabled={keepComputerAwakeUpdating}
                  ariaLabel={t('settings.window.keepComputerAwake')}
                  ariaDescribedBy={keepComputerAwakeError ? 'keep-awake-error' : undefined}
                  onChange={handleKeepComputerAwakeChange}
                />
              </div>
            )}
          </div>
        </>
      )}
    </Card>
  );

  const securitySection = (
    <Card
      title={<CardTitle icon={<Shield size={16} aria-hidden="true" className={styles.dataDirIcon} />} title={t('settings.nav.security')} />}
      className={styles.card}
    >
      <AdminAccountSection />
      <Divider />
      <PanelSecuritySection />
    </Card>
  );

  const modulesSection = (
    <Card
      title={<CardTitle icon={<EyeOutlined style={{ color: '#722ed1' }} />} title={t('settings.cards.tabVisibility')} />}
      className={styles.card}
      extra={
        <Button
          type={reorderMode ? 'primary' : 'text'}
          size="small"
          icon={<DragOutlined />}
          onClick={() => setReorderMode(!reorderMode)}
        >
          {t('settings.tabVisibility.sort')}
        </Button>
      }
    >
      <Text type="secondary" style={{ fontSize: 12, display: 'block', marginBottom: 12 }}>
        {navLayout === 'left'
          ? t('settings.tabVisibility.hintLeft')
          : t('settings.tabVisibility.hint')}
      </Text>
      <div className={styles.navLayoutConfig}>
        <div className={styles.navLayoutRow}>
          <Text type="secondary" className={styles.navLayoutLabel}>
            {t('settings.tabVisibility.navLayout')}
          </Text>
          <ManagementSegmented<'top' | 'left'>
            value={navLayout}
            ariaLabel={t('settings.tabVisibility.navLayout')}
            options={[
              { value: 'top', label: t('settings.tabVisibility.navLayoutTop') },
              { value: 'left', label: t('settings.tabVisibility.navLayoutLeft') },
            ]}
            onChange={(value) => {
              void setNavLayout(value === 'left' ? 'left' : 'top').catch((error) => {
                console.error('Failed to update navigation layout:', error);
              });
            }}
          />
        </div>
        <Text type="secondary" className={styles.navLayoutHint}>
          {t('settings.tabVisibility.navLayoutHint')}
        </Text>
      </div>
      <div className={styles.tabVisibilityRows}>
        <div className={styles.tabVisibilityRow}>
          <Text type="secondary" className={styles.tabVisibilityRowLabel}>
            {navLayout === 'left'
              ? t('settings.tabVisibility.mainNav')
              : t('settings.tabVisibility.codingTabs')}
          </Text>
          <DndContext
            sensors={sensors}
            collisionDetection={closestCenter}
            onDragEnd={handleDragEnd}
          >
            <SortableContext items={codingTabOrder} strategy={rectSortingStrategy}>
              <div className={styles.sortableChipList}>
                {codingTabOrder.map((key) => {
                  const pluginTabLabel = pluginTabLabelByKey.get(key);
                  const isPluginTab = pluginTabLabel !== undefined;
                  const isPluginPageTab = isPluginPageTabKey(key);
                  const isPluginChip = isPluginTab || isPluginPageTab;
                  return (
                    <SortableTabChip
                      key={key}
                      id={key}
                      label={pluginTabLabel ?? t(`subModules.${key}`)}
                      checked={isPluginChip ? true : visibleTabs.includes(key)}
                      onToggle={(checked) => handleCodingTabToggle(key, checked)}
                      reorderMode={reorderMode}
                      isPlugin={isPluginChip}
                      tooltip={
                        isPluginPageTab
                          ? t('settings.tabVisibility.pluginPageTabHint')
                          : isPluginChip
                            ? t('settings.tabVisibility.pluginTabHint')
                            : undefined
                      }
                      onPluginClick={
                        isPluginPageTab
                          ? () => handlePluginPageChipClick(key)
                          : isPluginChip
                            ? handlePluginChipClick
                            : undefined
                      }
                    />
                  );
                })}
              </div>
            </SortableContext>
          </DndContext>
        </div>
        <div className={styles.tabVisibilityRow}>
          <Text type="secondary" className={styles.tabVisibilityRowLabel}>
            {navLayout === 'left'
              ? t('settings.tabVisibility.bottomEntries')
              : t('settings.tabVisibility.otherModules')}
          </Text>
          <DndContext
            sensors={sensors}
            collisionDetection={closestCenter}
            onDragEnd={handleRightDragEnd}
          >
            <SortableContext items={supportedRightTabs} strategy={rectSortingStrategy}>
              <div className={styles.sortableChipList}>
                {supportedRightTabs.map((key) => (
                  <SortableTabChip
                    key={key}
                    id={key}
                    label={t(`subModules.${key}`)}
                    checked={visibleTabs.includes(key)}
                    onToggle={(checked) => handleOtherTabToggle(key, checked)}
                    reorderMode={reorderMode}
                  />
                ))}
              </div>
            </SortableContext>
          </DndContext>
        </div>
        <div
          className={`${styles.tabVisibilityRow} ${styles.tabVisibilityCollapsedSection}`}
        >
          <Text type="secondary" className={styles.tabVisibilityRowLabel}>
            {t('settings.tabVisibility.collapsedModules')}
          </Text>
          <div className={styles.tabVisibilityCollapsedContent}>
            {supportedVisibleRightTabs.length === 0 ? (
              <Text type="secondary" style={{ fontSize: 12 }}>
                {navLayout === 'left'
                  ? t('settings.tabVisibility.collapsedEmptyLeft')
                  : t('settings.tabVisibility.collapsedEmpty')}
              </Text>
            ) : (
              <div className={styles.otherTabList}>
                {supportedVisibleRightTabs.map((key) => (
                  <div
                    key={key}
                    className={`${styles.tabPill} ${collapsedToolbarTabs.includes(key) ? styles.tabPillActive : styles.tabPillInactive}`}
                    onClick={() =>
                      setCollapsedToolbarTabs(toggleCollapsedTab(collapsedToolbarTabs, key))
                    }
                  >
                    <span>{t(`subModules.${key}`)}</span>
                  </div>
                ))}
              </div>
            )}
            <Text type="secondary" className={styles.tabVisibilityCollapsedHint}>
              {navLayout === 'left'
                ? t('settings.tabVisibility.collapsedHintLeft')
                : t('settings.tabVisibility.collapsedHint')}
            </Text>
          </div>
        </div>
      </div>
    </Card>
  );

  const agentSection = <ControlApiSettingsCard />;

  const networkSection = (
    <Card
      title={<CardTitle icon={<Globe size={16} aria-hidden="true" className={styles.dataDirIcon} />} title={t('settings.nav.network')} />}
      className={styles.card}
    >
      <NetworkProxySettings />
    </Card>
  );

  const dataSection = (
    <Card
      title={<CardTitle icon={<CloudServerOutlined style={{ color: '#52c41a' }} />} title={t('settings.nav.data')} />}
      className={styles.card}
    >
      {/* Data Directory (custom path override, issue #345) */}
      <SectionTitle
        icon={<FolderOpen size={16} aria-hidden="true" className={styles.dataDirIcon} />}
        title={t('settings.dataDir.title')}
        extra={
          <Space size={4} wrap>
            <Button
              type="link"
              loading={dataDirBusy}
              disabled={!dataDirInfo || dataDirBusy || restoreLoading}
              onClick={() => void handleDataDirChange()}
            >
              {t('settings.dataDir.change')}
            </Button>
            <Button
              type="link"
              disabled={!dataDirInfo?.override || dataDirBusy || restoreLoading}
              onClick={() => void handleDataDirChange('reset')}
            >
              {t('settings.dataDir.reset')}
            </Button>
          </Space>
        }
      />
      <div className={styles.dataDirSection} aria-busy={dataDirBusy || (!dataDirInfo && !dataDirError)}>
        <div className={styles.dataDirRow}>
          <Text type="secondary">{t('settings.dataDir.current')}</Text>
          <div className={styles.dataDirValue}>
            <span>{dataDirInfo?.effective || (dataDirError ? '—' : t('common.loading'))}</span>
            {dataDirInfo && (
              <Text type="secondary">
                ({dataDirInfo.is_custom ? t('settings.dataDir.custom') : t('settings.dataDir.defaultTag')})
              </Text>
            )}
          </div>
        </div>
        {dataDirInfo?.restart_required && (
          <div className={styles.dataDirRow} role="status">
            <Text type="secondary">{t('settings.dataDir.nextStart')}</Text>
            <div className={styles.dataDirValue}>
              <span>{dataDirInfo.next_start}</span>
              <Text type="warning">{t('settings.dataDir.pending')}</Text>
              <Button type="link" size="small" onClick={promptRestart} disabled={dataDirBusy || restoreLoading}>
                {t('common.restart')}
              </Button>
              <Button type="link" size="small" onClick={() => void handleDataDirChange('cancel')} disabled={dataDirBusy || restoreLoading}>
                {t('settings.dataDir.cancelChange')}
              </Button>
            </div>
          </div>
        )}
        <Text type="secondary" className={styles.dataDirHint}>
          {t('settings.dataDir.hint')}
        </Text>
        {dataDirError && <Text type="danger" role="alert" className={styles.dataDirHint}>{dataDirError}</Text>}
      </div>

      <Divider />

      {/* models.dev model catalog */}
      <SectionTitle
        icon={<BookOpen size={16} aria-hidden="true" className={styles.dataDirIcon} />}
        title={t('settings.modelCatalog.title')}
        extra={
          <Button
            icon={<RefreshCw size={14} aria-hidden="true" />}
            loading={modelCatalogRefreshing}
            disabled={modelCatalogRefreshing}
            onClick={() => void handleRefreshModelCatalogs()}
          >
            {modelCatalogRefreshing
              ? t('settings.modelCatalog.refreshing')
              : t('settings.modelCatalog.refreshNow')}
          </Button>
        }
      />
      <div className={styles.dataDirSection} aria-busy={modelCatalogRefreshing}>
        <div className={styles.dataDirRow}>
          <Text type="secondary">{t('settings.modelCatalog.source')}</Text>
          <div className={styles.dataDirValue}>
            {modelCatalogStatus ? (
              <>
                <span>
                  {modelCatalogStatus.source === 'cache'
                    ? t('settings.modelCatalog.sourceCache')
                    : t('settings.modelCatalog.sourceBundled')}
                </span>
                <Text type="secondary">
                  {t('settings.modelCatalog.scale', {
                    providerCount: modelCatalogStatus.providerCount,
                    modelCount: modelCatalogStatus.modelCount,
                  })}
                </Text>
                <Text type="secondary">
                  {`· ${t('settings.modelCatalog.lastUpdated')} ${formatModelCatalogTime(modelCatalogStatus.updatedAt ?? null)}`}
                </Text>
              </>
            ) : (
              <span>{t('common.loading')}</span>
            )}
          </div>
        </div>
        <Text type="secondary" className={styles.dataDirHint}>
          {t('settings.modelCatalog.hint')}
        </Text>
      </div>

      <Divider />

      {/* Backup Settings */}
      <SectionTitle
        icon={<CloudSyncOutlined style={{ color: '#52c41a' }} />}
        title={t('settings.cards.backup')}
        extra={
          <Button
            type="text"
            icon={<EditOutlined />}
            size="small"
            onClick={() => setBackupModalOpen(true)}
          >
            {t('common.edit')}
          </Button>
        }
      />
      <div className={styles.backupTableWrap}>
        <Table<BackupSummaryRow>
          columns={backupColumns}
          dataSource={backupData}
          pagination={false}
          size="small"
          bordered
          tableLayout="fixed"
          components={backupTableComponents}
          scroll={{ x: backupScrollX }}
        />
      </div>
      <Space wrap>
        <Button
          type="primary"
          icon={<CloudUploadOutlined />}
          onClick={handleBackup}
          loading={backupLoading}
        >
          {t('settings.backupSettings.backupNow')}
        </Button>
        <Button icon={<CloudDownloadOutlined />} onClick={handleRestore} loading={restoreLoading}>
          {t('settings.backupSettings.restoreBackup')}
        </Button>
        {capabilities.supportsLocalFolderReveal && (
          <Typography.Link onClick={handleOpenDataDir} style={{ fontSize: 14 }}>
            {t('settings.backupSettings.openDataDir')}
          </Typography.Link>
        )}
      </Space>
      {autoBackupEnabled && (
        <div style={{ marginTop: 12 }}>
          <Text type="secondary" style={{ fontSize: 12 }}>
            {t('settings.autoBackup.statusEnabled')} | {t('settings.autoBackup.statusInterval', { days: autoBackupIntervalDays })} | {t('settings.autoBackup.lastTime')}: {lastAutoBackupTime ? formatBackupTime(lastAutoBackupTime) : t('settings.autoBackup.neverBackedUp')}
          </Text>
        </div>
      )}
    </Card>
  );

  const aboutSection = (
    <Card
      title={<CardTitle icon={<InfoCircleOutlined style={{ color: '#722ed1' }} />} title={t('settings.nav.about')} />}
      className={styles.card}
    >
      <div style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
          <Text>{t('settings.about.version')}:</Text>
          <Text strong>{appVersion || '-'}</Text>
        </div>
        {capabilities.supportsDesktopUpdater ? (
          <>
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
          <Text>{t('settings.about.autoCheckUpdate')}</Text>
          <AppSwitch
            checked={autoCheckUpdate}
            ariaLabel={t('settings.about.autoCheckUpdate')}
            onChange={setAutoCheckUpdate}
          />
        </div>
        <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
          <Space size={4}>
            <Text>{t('settings.about.receiveBetaUpdates')}</Text>
            <FieldHelp text={t('settings.about.receiveBetaUpdatesHelp')} />
          </Space>
          <AppSwitch
            checked={receiveBetaUpdates}
            ariaLabel={t('settings.about.receiveBetaUpdates')}
            onChange={setReceiveBetaUpdates}
          />
        </div>
        <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 12, flexWrap: 'wrap' }}>
            <Space size={4} style={{ flexShrink: 0 }}>
              <Text>{t('settings.about.updateMirror')}</Text>
              <FieldHelp text={t('settings.about.updateMirrorHelp')} />
            </Space>
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'flex-end', gap: 8, flex: '1 1 360px', minWidth: 0, flexWrap: 'wrap' }}>
              {isCustomUpdateMirror ? (
                <Input
                  value={customMirrorInput}
                  status={customMirrorError ? 'error' : undefined}
                  onChange={(e) => {
                    setCustomMirrorInput(e.target.value);
                    if (customMirrorError) {
                      setCustomMirrorError(null);
                    }
                  }}
                  onBlur={() => void commitCustomUpdateMirror()}
                  onPressEnter={() => void commitCustomUpdateMirror()}
                  placeholder={t('settings.about.updateMirrorPlaceholder')}
                  allowClear
                  style={{ flex: '1 1 220px', maxWidth: 320, minWidth: 160 }}
                />
              ) : null}
              <Select
                value={mirrorSelectValue}
                onChange={(value: string) => void handleUpdateMirrorSelectChange(value)}
                style={{ width: 220, flexShrink: 0 }}
                options={updateMirrorOptions}
              />
            </div>
          </div>
          {isCustomUpdateMirror && customMirrorError ? (
            <Text type="danger" role="alert" style={{ fontSize: 12, textAlign: 'right' }}>
              {customMirrorError}
            </Text>
          ) : null}
        </div>
        <Space wrap>
          <Button
            icon={<SyncOutlined spin={checkingUpdate} />}
            onClick={() => handleCheckUpdate()}
            loading={checkingUpdate}
          >
            {checkingUpdate ? t('settings.about.checking') : t('settings.about.checkUpdate')}
          </Button>
          {updateInfo?.hasUpdate && !updateInfo.scoopInstall && !updateInfo.debInstall && (
            <Button type="primary" onClick={handleGoToDownload}>
              {t('settings.about.goToDownload')} (v{updateInfo.latestVersion})
            </Button>
          )}
          {updateInfo?.hasUpdate && updateInfo.scoopInstall && (
            <Typography.Text type="warning">
              {t('settings.about.scoopUpdateHint', { version: updateInfo.latestVersion })}
            </Typography.Text>
          )}
          {updateInfo?.hasUpdate && updateInfo.debInstall && (
            <Typography.Text type="warning">
              {t('settings.about.debUpdateHint', { version: updateInfo.latestVersion })}{' '}
              <Typography.Link onClick={handleOpenReleasePage}>
                {t('settings.about.openDownloadPage')}
              </Typography.Link>
            </Typography.Text>
          )}
          <Button icon={<GithubOutlined />} onClick={handleOpenGitHub}>
            {t('settings.about.github')}
          </Button>
        </Space>
          </>
        ) : (
          <>
            <InlineNotice type="info" title={t('settings.about.dockerUpgradeHint')} />
            <Space wrap>
              <Button icon={<GithubOutlined />} onClick={handleOpenGitHub}>
                {t('settings.about.github')}
              </Button>
            </Space>
          </>
        )}

        {capabilities.supportsDesktopUpdater && (
          <>
        <Divider style={{ margin: 0 }} />

        <div className={styles.releaseNotes}>
          <div className={styles.releaseNotesHeader}>
            <Space size={8}>
              <Text strong>{t('settings.about.releaseNotes')}</Text>
              {updateInfo?.latestVersion ? (
                <Text type="secondary">v{updateInfo.latestVersion}</Text>
              ) : null}
            </Space>
            {updateInfo?.releaseUrl ? (
              <Typography.Link onClick={handleOpenReleasePage}>
                {t('settings.about.viewReleaseNotes')}
              </Typography.Link>
            ) : null}
          </div>
          {updateInfo?.releaseNotes ? (
            <div className={styles.releaseNotesBody}>
              <MarkdownPreview
                content={updateInfo.releaseNotes}
                style={{ background: 'transparent' }}
              />
            </div>
          ) : (
            <Text type="secondary" className={styles.releaseNotesEmpty}>
              {t('settings.about.releaseNotesEmpty')}
            </Text>
          )}
        </div>
          </>
        )}
      </div>
    </Card>
  );

  const sectionContent: Record<SettingsSection, React.ReactNode> = {
    general: generalSection,
    security: securitySection,
    modules: modulesSection,
    agent: agentSection,
    network: networkSection,
    data: dataSection,
    about: aboutSection,
  };

  // Hidden sections (e.g. `security` on desktop) fall back to `general` so the
  // sidebar always has a selected item and the detail pane is never empty.
  const resolvedActiveSection = resolveSettingsSection(activeSection, capabilities.runtimeMode);

  return (
    <>
      <SettingsSplitLayout
        items={settingNavItems}
        activeKey={resolvedActiveSection}
        onChange={(key) => {
          if (isSettingsSection(key)) {
            onSectionChange(key);
          }
        }}
        variant="page"
        collapsible
        title={t('settings.title')}
        ariaLabel={t('settings.title')}
      >
        {sectionContent[resolvedActiveSection]}
      </SettingsSplitLayout>

      {/* Dialogs stay mounted outside the split layout so switching categories
          never interrupts an update download or a backup/restore flow. */}
      <BackupSettingsModal
        open={backupModalOpen}
        onClose={() => {
          setBackupModalOpen(false);
          // The save path may have changed the repository connection; refresh the summary.
          refreshRepositoryConfig();
        }}
      />
      <RemoteBackupRestoreModal
        open={remoteRestoreChannel !== null}
        onClose={() => setRemoteRestoreChannel(null)}
        onSelect={handleRemoteRestoreSelect}
        loadFiles={remoteRestoreChannel === 'repository' ? handleListRepositoryBackups : handleListWebDAVBackups}
        deleteFile={remoteRestoreChannel === 'repository' ? handleDeleteRepositoryBackup : handleDeleteWebDAVBackup}
        currentHostLabel={remoteRestoreChannel === 'webdav' ? webdav.hostLabel : ''}
      />
      <PluginRestoreConflictModal
        open={pluginConflict !== null}
        conflicts={pluginConflict?.conflicts ?? []}
        busyPolicy={pluginConflictBusy}
        onCancel={() => {
          void handleCancelPluginConflict();
        }}
        onResolve={(policy) => {
          void handleResolvePluginConflict(policy);
        }}
      />

      <UpdateProgressModal
        open={updateModalOpen}
        progress={updateProgress}
        status={updateStatus}
        speed={updateSpeed}
        downloaded={updateDownloaded}
        total={updateTotal}
      />
    </>
  );
};

export default GeneralSettingsPage;
