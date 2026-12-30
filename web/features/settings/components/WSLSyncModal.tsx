/**
 * WSL Sync Settings Modal
 *
 * Modal for configuring WSL sync settings
 */

import React, { useState, useEffect, useCallback } from 'react';
import { Modal, Form, Switch, Select, Button, List, Space, Typography, Spin, Tag, Modal as AntdModal, Tabs, Tooltip, Progress, message } from '@/ui';
import { CheckCircleOutlined, CloseCircleOutlined, ReloadOutlined, DeleteOutlined, EditOutlined, PlusOutlined, ClearOutlined, CodeOutlined, FolderOpenOutlined } from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import { useWSLSync } from '@/features/settings/hooks/useWSLSync';
import { useSyncScopeFilter } from '@/features/settings/hooks/useSyncScopeFilter';
import { useSettingsStore } from '@/stores';
import {
  isBuiltInDefaultMappingName,
  translateDefaultMappingName,
  translateSyncMessage,
} from '@/features/settings/utils/syncMessageTranslator';
import { FileMappingModal } from './FileMappingModal';
import {
  wslDeleteFileMapping,
  wslResetFileMappings,
  wslOpenTerminal,
  wslOpenFolder,
  wslGetDistroState,
  wslSetMcpSyncFilter,
  wslSetSkillsSyncFilter,
} from '@/services/wslSyncApi';
import { DEFAULT_SSH_DIRECTORY_EXCLUDES } from '@/types/sshsync';
import type { SyncScopeMode } from '@/types/sshsync';
import type { FileMapping, WslDirectModuleStatus } from '@/types/wslsync';
import SyncScopePanel, { SyncScopeTabLabel } from './SyncScopePanel';

const { Text } = Typography;

// Module display names
const MODULE_NAMES: Record<string, string> = {
  opencode: 'OpenCode',
  claude: 'Claude Code',
  codex: 'Codex',
  grok: 'Grok',
  kimi: 'Kimi',
  openclaw: 'OpenClaw',
  geminicli: 'Gemini',
  zcode: 'ZCode',
  pi: 'Pi',
  oh_my_pi: 'omp',
  omo_native: 'omo',
  hermes: 'Hermes',
  dsh: 'dsh',
  workbuddy: 'WorkBuddy',
  codebuddy: 'CodeBuddy',
};

// Module tag colors
const MODULE_COLORS: Record<string, string> = {
  opencode: 'blue',
  claude: 'purple',
  codex: 'orange',
  grok: 'gold',
  kimi: 'lime',
  openclaw: 'green',
  geminicli: 'cyan',
  zcode: 'volcano',
  pi: 'magenta',
  oh_my_pi: 'magenta',
  omo_native: 'gold',
  hermes: 'volcano',
  dsh: 'red',
  workbuddy: 'blue',
  codebuddy: 'purple',
};

// Map sync module keys to visibleTabs keys. Every coding module must be mapped,
// otherwise the visibleModuleKeys filter below hides that module's tab from the
// modal (and an unmapped tab is force-skipped during sync). Keep in sync with
// useWSLSync.ts / useSSHSync.ts / SSHSyncModal.tsx.
const MODULE_TO_TAB: Record<string, string> = {
  opencode: 'opencode',
  claude: 'claudecode',
  codex: 'codex',
  grok: 'grok',
  kimi: 'kimi',
  openclaw: 'openclaw',
  geminicli: 'geminicli',
  zcode: 'zcode',
  pi: 'pi',
  oh_my_pi: 'oh_my_pi',
  omo_native: 'omo_native',
  hermes: 'hermes',
  dsh: 'dsh',
  workbuddy: 'workbuddy',
  codebuddy: 'codebuddy',
};

const ALL_MODULE_KEYS = ['opencode', 'claude', 'codex', 'grok', 'kimi', 'geminicli', 'zcode', 'openclaw', 'pi', 'oh_my_pi', 'omo_native', 'hermes', 'dsh', 'workbuddy', 'codebuddy'];

interface WSLSyncModalProps {
  open: boolean;
  onClose: () => void;
}

export const WSLSyncModal: React.FC<WSLSyncModalProps> = ({ open, onClose }) => {
  const { t } = useTranslation();
  const {
    config,
    status,
    loading,
    syncing,
    loadError,
    syncProgress,
    moduleStatuses,
    loadConfig,
    loadStatus,
    saveConfig,
    sync,
    detect,
    checkDistro,
  } = useWSLSync();
  const { visibleTabs } = useSettingsStore();

  // Filter module keys by visibleTabs
  const visibleModuleKeys = ALL_MODULE_KEYS.filter((k) => visibleTabs.includes(MODULE_TO_TAB[k]));
  const firstVisibleModuleTab = visibleModuleKeys[0] || 'all';

  const [form] = Form.useForm();
  const [enabled, setEnabled] = useState(false);
  const [distro, setDistro] = useState('Ubuntu');
  const [distros, setDistros] = useState<string[]>([]);
  const [distroStatus, setDistroStatus] = useState<'checking' | 'available' | 'unavailable'>('checking');
  const [distroState, setDistroState] = useState<'Running' | 'Stopped' | 'Unknown'>('Unknown');
  const [editingMapping, setEditingMapping] = useState<FileMapping | null>(null);
  const [mappingModalOpen, setMappingModalOpen] = useState(false);
  const [activeModuleTab, setActiveModuleTab] = useState<string>(visibleModuleKeys[0] || 'all');

  const {
    syncScopeEnabled,
    skillsSyncMode,
    skillsSyncIds,
    skillsScopeSaving,
    mcpSyncMode,
    mcpSyncIds,
    mcpScopeSaving,
    setSyncScopeEnabled,
    setSkillsScope,
    setMcpScope,
  } = useSyncScopeFilter({
    config,
    persistSkills: wslSetSkillsSyncFilter,
    persistMcp: wslSetMcpSyncFilter,
    onPersistError: (error, kind) => {
      const detail = error instanceof Error ? error.message : String(error);
      const prefix =
        kind === 'skills'
          ? t('settings.syncScope.skills.saveFailed')
          : t('settings.syncScope.mcp.saveFailed');
      message.error(detail ? `${prefix}: ${detail}` : prefix);
    },
  });

  const getMappingDisplayName = useCallback((mapping: FileMapping) => {
    if (isBuiltInDefaultMappingName(mapping.id, mapping.name)) {
      return translateDefaultMappingName(mapping.id, t);
    }
    return mapping.name;
  }, [t]);

  const getProgressDisplayName = useCallback((currentItem: string) => {
    const mapping = config?.fileMappings?.find((item) => item.name === currentItem);
    return mapping ? getMappingDisplayName(mapping) : currentItem;
  }, [config?.fileMappings, getMappingDisplayName]);

  const moduleStatusMap = React.useMemo(() => {
    return new Map(moduleStatuses.map((item) => [item.module, item] as const));
  }, [moduleStatuses]);

  const getModuleStatus = useCallback((module: string): WslDirectModuleStatus | undefined => {
    return moduleStatusMap.get(module);
  }, [moduleStatusMap]);

  const isModuleDisabled = useCallback((module: string) => {
    return Boolean(getModuleStatus(module)?.isWslDirect);
  }, [getModuleStatus]);

  const getDirectoryExcludes = useCallback((mapping: FileMapping): string[] => {
    if (!mapping.isDirectory) {
      return [];
    }
    return mapping.directoryExcludes ?? [...DEFAULT_SSH_DIRECTORY_EXCLUDES];
  }, []);

  const areAllVisibleModulesWslDirect = React.useMemo(() => {
    return visibleModuleKeys.length > 0 && visibleModuleKeys.every((moduleKey) => isModuleDisabled(moduleKey));
  }, [visibleModuleKeys, isModuleDisabled]);

  const isSyncActionDisabled = syncing || (areAllVisibleModulesWslDirect && !config?.syncMcp && !config?.syncSkills);

  const getModuleDisabledReason = useCallback((module: string) => {
    const reason = getModuleStatus(module)?.reason;
    if (!reason || reason === 'wsl_direct_config_path') {
      return t('settings.wsl.wslDirectHint');
    }
    return reason;
  }, [getModuleStatus, t]);

  const getProgressMessage = useCallback(() => {
    if (!syncProgress) {
      return '';
    }

    if (syncProgress.phase === 'files') {
      if (syncProgress.current === 0) {
        return t('settings.wsl.progress.preparingFiles', { total: syncProgress.total });
      }

      return t('settings.wsl.progress.filesWithName', {
        current: syncProgress.current,
        total: syncProgress.total,
        name: getProgressDisplayName(syncProgress.currentItem),
      });
    }

    if (syncProgress.phase === 'skills') {
      if (syncProgress.current === 0) {
        return t('settings.wsl.progress.preparingSkills', { total: syncProgress.total });
      }

      return t('settings.wsl.progress.skillsWithName', {
        current: syncProgress.current,
        total: syncProgress.total,
        name: syncProgress.currentItem,
      });
    }

    return translateSyncMessage(syncProgress.message, 'wsl', t);
  }, [getProgressDisplayName, syncProgress, t]);

  // Initialize form when config loads
  useEffect(() => {
    if (!config) {
      return;
    }

    setEnabled(config.enabled);
    setDistro(config.distro);

    if (open) {
      form.setFieldsValue({
        enabled: config.enabled,
        distro: config.distro,
      });
    }
  }, [config, form, open]);

  const isScopeTabActive = activeModuleTab === 'skills' || activeModuleTab === 'mcp';

  // Fall back to a visible tab if a scope tab disappears (for example when
  // the custom Skills/MCP scope switch is turned off by an external config event).
  useEffect(() => {
    if (!syncScopeEnabled && (activeModuleTab === 'skills' || activeModuleTab === 'mcp')) {
      setActiveModuleTab(firstVisibleModuleTab);
    }
  }, [activeModuleTab, firstVisibleModuleTab, syncScopeEnabled]);

  // Detect WSL when modal opens
  const detectWSL = useCallback(async () => {
    try {
      const result = await detect();
      setDistros(result.distros);
      if (result.distros.length > 0) {
        setDistro((current) => current || result.distros[0]);
      }
    } catch (error) {
      console.error('Failed to detect WSL:', error);
    }
  }, [detect]);

  useEffect(() => {
    if (open) {
      loadConfig();
      loadStatus();
      detectWSL();
    }
  }, [open, detectWSL, loadConfig, loadStatus]);

  // Check distro availability
  const checkDistroAvailability = useCallback(async () => {
    setDistroStatus('checking');
    try {
      const result = await checkDistro(distro);
      setDistroStatus(result.available ? 'available' : 'unavailable');
      // Also get running state
      if (result.available) {
        const state = await wslGetDistroState(distro);
        setDistroState(state as 'Running' | 'Stopped' | 'Unknown');
      } else {
        setDistroState('Unknown');
      }
    } catch (error) {
      setDistroStatus('unavailable');
      setDistroState('Unknown');
    }
  }, [checkDistro, distro]);

  useEffect(() => {
    if (open && distro) {
      checkDistroAvailability();
    }
  }, [open, distro, checkDistroAvailability]);

  // Handle enabled switch change - save immediately
  const handleEnabledChange = async (checked: boolean) => {
    if (!config) return;
    setEnabled(checked);
    try {
      await saveConfig({
        ...config,
        enabled: checked,
        distro,
        // Keep the latest local values; the config snapshot may not have been
        // reloaded yet after a single-field Skills/MCP filter patch.
        skillsSyncFilterEnabled: syncScopeEnabled,
        skillsSyncMode,
        skillsSyncIds,
        mcpSyncMode,
        mcpSyncIds,
      });
    } catch (error) {
      console.error('Failed to save enabled state:', error);
    }
  };

  // Handle distro change - save immediately
  const handleDistroChange = async (value: string) => {
    if (!config) return;
    setDistro(value);
    try {
      await saveConfig({
        ...config,
        enabled,
        distro: value,
        skillsSyncFilterEnabled: syncScopeEnabled,
        skillsSyncMode,
        skillsSyncIds,
        mcpSyncMode,
        mcpSyncIds,
      });
      // Check if new distro is available
      setDistroStatus('checking');
      const result = await checkDistro(value);
      setDistroStatus(result.available ? 'available' : 'unavailable');
      // Also get running state
      if (result.available) {
        const state = await wslGetDistroState(value);
        setDistroState(state as 'Running' | 'Stopped' | 'Unknown');
      } else {
        setDistroState('Unknown');
      }
    } catch (error) {
      console.error('Failed to save distro:', error);
    }
  };

  const handleSyncScopeEnabledChange = (checked: boolean) => {
    setSyncScopeEnabled(checked);
    if (checked) {
      setActiveModuleTab('skills');
    } else if (activeModuleTab === 'skills' || activeModuleTab === 'mcp') {
      setActiveModuleTab(firstVisibleModuleTab);
    }
  };

  const handleSkillsScopeChange = (nextMode: SyncScopeMode, nextSkillIds: string[]) =>
    setSkillsScope(nextMode, nextSkillIds);

  const handleMcpScopeChange = (nextMode: SyncScopeMode, nextMcpIds: string[]) =>
    setMcpScope(nextMode, nextMcpIds);

  const handleSyncNow = async () => {
    try {
      await sync();
    } catch (error) {
      console.error('Failed to sync:', error);
    }
  };

  const handleEditMapping = (mapping: FileMapping) => {
    setEditingMapping(mapping);
    setMappingModalOpen(true);
  };

  const handleAddMapping = (module: string) => {
    // Create a new mapping with the selected module
    const newMapping: FileMapping = {
      id: '',
      name: '',
      module,
      windowsPath: '',
      wslPath: '',
      enabled: true,
      isPattern: false,
      isDirectory: false,
      directoryExcludes: [...DEFAULT_SSH_DIRECTORY_EXCLUDES],
      cleanupPaths: [],
    };
    setEditingMapping(newMapping);
    setMappingModalOpen(true);
  };

  const handleMappingModalClose = () => {
    setMappingModalOpen(false);
    setEditingMapping(null);
  };

  const handleDeleteMapping = (mapping: FileMapping) => {
    AntdModal.confirm({
      title: t('settings.wsl.deleteMappingConfirm'),
      content: t('settings.wsl.deleteMappingConfirmMessage', { name: mapping.name }),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          await wslDeleteFileMapping(mapping.id);
        } catch (error) {
          console.error('Failed to delete mapping:', error);
        }
      },
    });
  };

  const handleResetMappings = () => {
    AntdModal.confirm({
      title: t('settings.wsl.resetMappingsTitle'),
      content: t('settings.wsl.resetMappingsContent'),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          await wslResetFileMappings();
        } catch (error) {
          console.error('Failed to reset mappings:', error);
        }
      },
    });
  };

  const formatSyncTime = (time?: string) => {
    if (!time) return t('settings.wsl.never');
    return new Date(time).toLocaleString();
  };

  const handleOpenTerminal = async () => {
    try {
      await wslOpenTerminal(distro);
    } catch (error) {
      console.error('Failed to open WSL terminal:', error);
    }
  };

  const handleOpenFolder = async () => {
    try {
      await wslOpenFolder(distro);
    } catch (error) {
      console.error('Failed to open WSL folder:', error);
    }
  };

  const getStatusIcon = () => {
    if (!status) return null;

    if (status.lastSyncStatus === 'success') {
      return <CheckCircleOutlined style={{ color: '#52c41a' }} />;
    }
    if (status.lastSyncStatus === 'error') {
      return <CloseCircleOutlined style={{ color: '#ff4d4f' }} />;
    }
    return null;
  };

  // Render mapping list for a specific module or all
  const renderMappingList = (mappings: FileMapping[], moduleFilter: string) => {
    const moduleDisabled = moduleFilter !== 'all' && isModuleDisabled(moduleFilter);
    const filteredMappings = moduleFilter === 'all'
      ? mappings
      : mappings.filter(m => m.module === moduleFilter);

    return (
      <>
        {['all', 'claude', 'codex', 'zcode', 'geminicli', 'codebuddy'].includes(moduleFilter) && (
          <div style={{ marginBottom: 12 }}>
            <Text style={{ display: 'block', marginBottom: 4 }}>
              {t('settings.wsl.hostLocalFieldsTitle')}
            </Text>
            <Text type="secondary" style={{ display: 'block', fontSize: 12 }}>
              {t('settings.wsl.hostLocalFieldsHint')}
            </Text>
          </div>
        )}
        <div style={{ marginBottom: 12, display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
          <Text type="secondary">
            {moduleFilter === 'all' ? t('settings.wsl.allMappings') : MODULE_NAMES[moduleFilter]} - {filteredMappings.length} {t('settings.wsl.mappings')}
          </Text>
          {moduleFilter !== 'all' && (
            <Button
              type="dashed"
              size="small"
              icon={<PlusOutlined />}
              onClick={() => handleAddMapping(moduleFilter)}
              disabled={!enabled || moduleDisabled}
            >
              {t('settings.wsl.addMapping')}
            </Button>
          )}
        </div>
        <List
          size="small"
          dataSource={filteredMappings}
          renderItem={(item: FileMapping) => (
            <List.Item>
              <List.Item.Meta
                title={
                  <div style={{ display: 'flex', alignItems: 'center', width: '100%' }}>
                    <Space>
                      <Text>{getMappingDisplayName(item)}</Text>
                      <Tag color={MODULE_COLORS[item.module] || 'default'}>{MODULE_NAMES[item.module] || item.module}</Tag>
                      {!item.enabled && <Tag>{t('settings.wsl.disabled')}</Tag>}
                      {isModuleDisabled(item.module) && <Tag color="default">{t('settings.wsl.inWsl')}</Tag>}
                    </Space>
                    <div
                      style={{
                        marginInlineStart: 'auto',
                        flexShrink: 0,
                        display: 'flex',
                        alignItems: 'center',
                        gap: 4,
                      }}
                    >
                      <Tooltip title={t('common.edit')}>
                        <Button
                          type="text"
                          size="small"
                          icon={<EditOutlined />}
                          onClick={() => handleEditMapping(item)}
                          disabled={!enabled || isModuleDisabled(item.module)}
                        />
                      </Tooltip>
                      <Tooltip title={t('common.delete')}>
                        <Button
                          type="text"
                          size="small"
                          danger
                          icon={<DeleteOutlined />}
                          onClick={() => handleDeleteMapping(item)}
                          disabled={!enabled || isModuleDisabled(item.module)}
                        />
                      </Tooltip>
                    </div>
                  </div>
                }
                description={
                  <Space orientation="vertical" size={2}>
                    <Text type="secondary" style={{ fontSize: 12 }}>
                      {item.windowsPath} → {item.wslPath}
                    </Text>
                    {item.isDirectory && getDirectoryExcludes(item).length > 0 && (
                      <Space size={[4, 2]} wrap>
                        <Text type="secondary" style={{ fontSize: 12 }}>
                          {t('settings.wsl.directoryExcludes')}:
                        </Text>
                        {getDirectoryExcludes(item).map((exclude) => (
                          <Tag
                            key={exclude}
                            color="default"
                            style={{ marginInlineEnd: 0, fontSize: 11, lineHeight: '18px' }}
                          >
                            {exclude}
                          </Tag>
                        ))}
                      </Space>
                    )}
                    {(item.cleanupPaths?.length ?? 0) > 0 && (
                      <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                        <Text type="secondary" style={{ fontSize: 12, flexShrink: 0 }}>
                          {t('settings.wsl.cleanupPaths')}:
                        </Text>
                        <Space size={[4, 2]} wrap>
                          {item.cleanupPaths.map((cleanupPath) => (
                            <Tag
                              key={cleanupPath}
                              color="default"
                              style={{ marginInlineEnd: 0, fontSize: 11, lineHeight: '18px' }}
                            >
                              {cleanupPath}
                            </Tag>
                          ))}
                        </Space>
                      </div>
                    )}
                  </Space>
                }
              />
            </List.Item>
          )}
          locale={{ emptyText: t('settings.wsl.noMappings') }}
        />
      </>
    );
  };

  return (
    <>
      <Modal
        title={t('settings.wsl.title')}
        open={open}
        onCancel={onClose}
        width={STANDARD_FORM_MODAL_WIDTH}
        footer={null}
      >
        <Spin spinning={loading}>
          {loadError && (
            <InlineNotice
              type="error"
              title={loadError}
              style={{ marginBottom: 16 }}
            />
          )}
          <Form form={form} layout="horizontal">
            {/* Enable WSL Sync - left-right layout */}
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 4 }}>
              <Text>{t('settings.wsl.enableSync')}</Text>
              <Switch
                checked={enabled}
                onChange={handleEnabledChange}
              />
            </div>
            <Text type="secondary" style={{ fontSize: 12, marginBottom: 16, display: 'block' }}>
              {t('settings.wsl.enableSyncSubtitle')}
            </Text>

            {/* WSL Distro - left-right layout */}
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 16 }}>
              <Text>{t('settings.wsl.distro')}</Text>
              <Select
                value={distro}
                onChange={handleDistroChange}
                disabled={!enabled || distros.length === 0}
                style={{ width: 200 }}
              >
                {distros.map((d) => (
                  <Select.Option key={d} value={d}>
                    {d}
                  </Select.Option>
                ))}
              </Select>
            </div>

            {/* Connection Status - left-right layout */}
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 16 }}>
              <Space>
                <Text>{t('settings.wsl.connectionStatus')}:</Text>
                {distroStatus === 'checking' && <Spin size="small" />}
                {distroStatus === 'available' && (
                  <Tooltip title={t('settings.wsl.connectionStatusTooltip')}>
                    <Tag color="success">{t('settings.wsl.connected')}</Tag>
                  </Tooltip>
                )}
                {distroStatus === 'unavailable' && (
                  <Tag color="error">{t('settings.wsl.disconnected')}</Tag>
                )}
                {distroStatus === 'available' && (
                  <Tooltip title={t('settings.wsl.runningStateTooltip')}>
                    <Tag color={distroState === 'Running' ? 'processing' : 'default'}>
                      {distroState === 'Running' ? t('settings.wsl.running') : t('settings.wsl.stopped')}
                    </Tag>
                  </Tooltip>
                )}
              </Space>
              <Space>
                <Button
                  icon={<CodeOutlined />}
                  onClick={handleOpenTerminal}
                  disabled={!enabled || distroStatus !== 'available'}
                  size="small"
                  title={t('settings.wsl.openTerminal')}
                >
                  {t('settings.wsl.terminal')}
                </Button>
                <Button
                  icon={<FolderOpenOutlined />}
                  onClick={handleOpenFolder}
                  disabled={!enabled || distroStatus !== 'available'}
                  size="small"
                  title={t('settings.wsl.openFolder')}
                >
                  {t('settings.wsl.fileManager')}
                </Button>
                <Button
                  icon={<ReloadOutlined />}
                  onClick={checkDistroAvailability}
                  disabled={!enabled}
                  size="small"
                >
                  {t('settings.wsl.detectWSL')}
                </Button>
              </Space>
            </div>

            {/* Custom Skills/MCP sync scope switch */}
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', marginBottom: 4 }}>
              <Text>{t('settings.syncScope.customScopeSwitchLabel')}</Text>
              <Switch
                aria-label={t('settings.syncScope.customScopeSwitchLabel')}
                checked={syncScopeEnabled}
                onChange={handleSyncScopeEnabledChange}
                disabled={!enabled}
              />
            </div>
            <Text type="secondary" style={{ fontSize: 12, marginBottom: 16, display: 'block' }}>
              {t('settings.syncScope.customScopeSwitchHint')}
            </Text>

            {/* File Mappings with Tabs */}
            <div style={{ marginTop: 24 }}>
              <Tabs
                size="small"
                tabBarGutter={12}
                activeKey={activeModuleTab}
                onChange={setActiveModuleTab}
                tabBarExtraContent={
                  !isScopeTabActive && (config?.fileMappings?.length ?? 0) > 0 ? (
                    <Button
                      type="link"
                      size="small"
                      danger
                      icon={<ClearOutlined />}
                      onClick={handleResetMappings}
                      disabled={!enabled}
                    >
                      {t('common.reset')}
                    </Button>
                  ) : null
                }
                items={[
                  {
                    key: 'all',
                    label: `${t('settings.wsl.allMappings')} (${config?.fileMappings?.filter(m => visibleModuleKeys.includes(m.module)).length || 0})`,
                    children: renderMappingList(config?.fileMappings?.filter(m => visibleModuleKeys.includes(m.module)) || [], 'all'),
                  },
                  ...(syncScopeEnabled
                    ? [
                        {
                          key: 'skills',
                          label: (
                            <SyncScopeTabLabel
                              kind="skills"
                              mode={skillsSyncMode}
                              selectedCount={skillsSyncIds.length}
                            />
                          ),
                          children: (
                            <SyncScopePanel
                              kind="skills"
                              open={open}
                              disabled={!enabled}
                              mode={skillsSyncMode}
                              selectedIds={skillsSyncIds}
                              saving={skillsScopeSaving}
                              onChange={handleSkillsScopeChange}
                            />
                          ),
                        },
                        {
                          key: 'mcp',
                          label: (
                            <SyncScopeTabLabel
                              kind="mcp"
                              mode={mcpSyncMode}
                              selectedCount={mcpSyncIds.length}
                            />
                          ),
                          children: (
                            <SyncScopePanel
                              kind="mcp"
                              open={open}
                              disabled={!enabled}
                              mode={mcpSyncMode}
                              selectedIds={mcpSyncIds}
                              saving={mcpScopeSaving}
                              onChange={handleMcpScopeChange}
                            />
                          ),
                        },
                      ]
                    : []),
                  ...visibleModuleKeys.map((moduleKey) => {
                    const disabled = isModuleDisabled(moduleKey);
                    const labelContent = (
                      <Space>
                        <span>{MODULE_NAMES[moduleKey]}</span>
                        <Tag color={MODULE_COLORS[moduleKey]} style={{ marginRight: 0 }}>
                          {config?.fileMappings?.filter(m => m.module === moduleKey).length || 0}
                        </Tag>
                      </Space>
                    );
                    return {
                      key: moduleKey,
                      label: disabled ? (
                        <Tooltip title={getModuleDisabledReason(moduleKey)}>
                          <span style={{ color: 'var(--color-text-tertiary)' }}>{labelContent}</span>
                        </Tooltip>
                      ) : labelContent,
                      disabled,
                      children: disabled ? (
                        <InlineNotice
                          type="info"
                          title={getModuleDisabledReason(moduleKey)}
                        />
                      ) : renderMappingList(config?.fileMappings || [], moduleKey),
                    };
                  }),
                ]}
              />
            </div>

            {!isScopeTabActive && (
              <div style={{ fontSize: 12, color: 'var(--color-text-tertiary)', borderLeft: '2px solid var(--color-border)', paddingLeft: 8, marginTop: 8 }}>
                {t('settings.wsl.autoSyncHint')}
              </div>
            )}

            {/* Sync Status - left-right layout */}
            <div style={{ marginTop: 24, padding: 12, background: 'var(--color-bg-elevated)', borderRadius: 4 }}>
              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                <Space>
                  <Text>{t('settings.wsl.lastSyncTime')}:</Text>
                  <Text>{formatSyncTime(status?.lastSyncTime)}</Text>
                  {getStatusIcon()}
                </Space>
                <Button
                  type="primary"
                  icon={<ReloadOutlined />}
                  onClick={handleSyncNow}
                  disabled={isSyncActionDisabled}
                  loading={syncing}
                >
                  {t('settings.wsl.syncNow')}
                </Button>
              </div>
              {/* Sync Progress */}
              {syncing && syncProgress && (
                <div style={{ marginTop: 12 }}>
                  <div style={{ marginBottom: 4 }}>
                    <Text type="secondary">{getProgressMessage()}</Text>
                  </div>
                  <Progress
                    percent={syncProgress.total > 0 ? Math.round((syncProgress.current / syncProgress.total) * 100) : 0}
                    size="small"
                    status="active"
                  />
                </div>
              )}
              {status?.lastSyncError && (
                <InlineNotice
                  type="error"
                  title={translateSyncMessage(status.lastSyncError, 'wsl', t)}
                  style={{ marginTop: 12 }}
                />
              )}
              {status?.lastSyncWarnings && status.lastSyncWarnings.length > 0 && (
                <div
                  style={{
                    marginTop: 12,
                    fontSize: 12,
                    color: 'var(--color-text-tertiary)',
                    borderLeft: '2px solid var(--color-border)',
                    paddingLeft: 8,
                  }}
                >
                  <div style={{ marginBottom: 2 }}>{t('settings.wsl.lastSyncWarnings')}</div>
                  <ul
                    style={{
                      margin: 0,
                      paddingLeft: 16,
                      display: 'flex',
                      flexDirection: 'column',
                      gap: 2,
                    }}
                  >
                    {status.lastSyncWarnings.map((warning) => (
                      <li key={warning} style={{ lineHeight: 1.5, wordBreak: 'break-all' }}>
                        {translateSyncMessage(warning, 'wsl', t)}
                      </li>
                    ))}
                  </ul>
                </div>
              )}
            </div>
          </Form>
        </Spin>

        <FileMappingModal
          open={mappingModalOpen}
          onClose={handleMappingModalClose}
          mapping={editingMapping}
        />
      </Modal>
    </>
  );
};
