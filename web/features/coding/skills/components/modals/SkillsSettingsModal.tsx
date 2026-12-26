import React from 'react';
import { Modal, InputNumber, Button, Checkbox, message, Form, Input, Space, Tooltip, Radio } from 'antd';
import { FolderOpenOutlined, DeleteOutlined, PlusOutlined, ClearOutlined, ReloadOutlined, SwapOutlined, ClockCircleOutlined } from '@ant-design/icons';
import { open } from '@tauri-apps/plugin-dialog';
import { revealItemInDir } from '@tauri-apps/plugin-opener';
import { useTranslation } from 'react-i18next';
import { useRuntimeStore } from '@/stores/runtimeStore';
import InlineNotice from '@/components/common/InlineNotice';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import { AppSwitch } from '@/components/common/AppSwitch';
import type { ToolInfo, CustomTool, SkillViewMode, CentralRepoPathPreview, CentralRepoScan } from '../../types';
import * as api from '../../services/skillsApi';
import { useSkillsStore } from '../../stores/skillsStore';
import { refreshTrayMenu } from '@/services/appApi';
import {
  parseManagementGridColumnSetting,
  type ManagementGridColumnSetting,
} from '@/features/coding/shared/management';
import { ToolIcon } from '@/features/coding/shared/toolIcon/ToolIcon';
import styles from './SkillsSettingsModal.module.less';

const pad2 = (value: number) => String(value).padStart(2, '0');
const HOUR_OPTIONS = Array.from({ length: 24 }, (_, i) => pad2(i));
const MINUTE_OPTIONS = Array.from({ length: 60 }, (_, i) => pad2(i));

interface SkillsSettingsModalProps {
  open: boolean;
  cardColumnSetting?: ManagementGridColumnSetting;
  cardColumnOptions?: readonly ManagementGridColumnSetting[];
  onCardColumnSettingChange?: (value: ManagementGridColumnSetting) => void;
  onDefaultViewModeApply?: (mode: SkillViewMode) => void;
  onToolMenuPreferencesChange?: (preferences: {
    preferredTools: string[];
    limitAddMoreToPreferredTools: boolean;
  }) => void;
  onClose: () => void;
}

export const SkillsSettingsModal: React.FC<SkillsSettingsModalProps> = ({
  open: isOpen,
  cardColumnSetting,
  cardColumnOptions,
  onCardColumnSettingChange,
  onDefaultViewModeApply,
  onToolMenuPreferencesChange,
  onClose,
}) => {
  const { t } = useTranslation();
  const { loadToolStatus, skills, loadSkills, loadCentralRepoPath } = useSkillsStore();
  const [form] = Form.useForm();
  const [path, setPath] = React.useState('');
  const [pathUsesDefault, setPathUsesDefault] = React.useState(false);
  const [pathWarning, setPathWarning] = React.useState<string | null>(null);
  const [pathActionLoading, setPathActionLoading] = React.useState(false);
  const [pathPreview, setPathPreview] = React.useState<CentralRepoPathPreview | null>(null);
  const [selectedMigrations, setSelectedMigrations] = React.useState<string[]>([]);
  const [selectedRepairs, setSelectedRepairs] = React.useState<string[]>([]);
  const [selectedAdoptions, setSelectedAdoptions] = React.useState<string[]>([]);
  const [scanResult, setScanResult] = React.useState<CentralRepoScan | null>(null);
  const [selectedScanRepairs, setSelectedScanRepairs] = React.useState<string[]>([]);
  const [selectedScanAdoptions, setSelectedScanAdoptions] = React.useState<string[]>([]);
  const [cleanupDays, setCleanupDays] = React.useState(30);
  const [ttlSecs, setTtlSecs] = React.useState(60);
  const [loading, setLoading] = React.useState(false);
  const [clearingCache, setClearingCache] = React.useState(false);
  const [allTools, setAllTools] = React.useState<ToolInfo[]>([]);
  const [preferredTools, setPreferredTools] = React.useState<string[]>([]);
  const [limitAddMoreToPreferredTools, setLimitAddMoreToPreferredTools] = React.useState(false);
  const [customTools, setCustomTools] = React.useState<CustomTool[]>([]);
  const [addingTool, setAddingTool] = React.useState(false);
  const [showAddCustomModal, setShowAddCustomModal] = React.useState(false);
  const [showInTray, setShowInTray] = React.useState(false);
  const supportsTray = useRuntimeStore((state) => state.capabilities.supportsTray);
  const supportsLocalFolderReveal = useRuntimeStore((state) => state.capabilities.supportsLocalFolderReveal);
  const [defaultViewMode, setDefaultViewMode] = React.useState<SkillViewMode>('flat');
  const [autoUpdateEnabled, setAutoUpdateEnabled] = React.useState(false);
  const [scheduleMode, setScheduleMode] = React.useState<'daily' | 'cron'>('daily');
  const [dailyHour, setDailyHour] = React.useState('09');
  const [dailyMinute, setDailyMinute] = React.useState('30');
  const [cronExpr, setCronExpr] = React.useState('0 3 * * *');
  const [previewTimes, setPreviewTimes] = React.useState<string[]>([]);
  const [previewError, setPreviewError] = React.useState<string | null>(null);
  const [previewLoading, setPreviewLoading] = React.useState(false);
  const [previewModalOpen, setPreviewModalOpen] = React.useState(false);
  const [showClearAllModal, setShowClearAllModal] = React.useState(false);
  const [clearAllConfirmText, setClearAllConfirmText] = React.useState('');
  const [clearingAll, setClearingAll] = React.useState(false);

  // Load settings on mount
  React.useEffect(() => {
    loadPathStatus();
    api.getGitCacheCleanupDays().then(setCleanupDays).catch(console.error);
    api.getGitCacheTtlSecs().then(setTtlSecs).catch(console.error);
    api.getShowSkillsInTray().then(setShowInTray).catch(console.error);
    api.getDefaultViewMode().then(setDefaultViewMode).catch(console.error);
    api.getLimitAddMoreToPreferredTools().then(setLimitAddMoreToPreferredTools).catch(console.error);
    api.getAutoUpdate().then((config) => {
      setAutoUpdateEnabled(config.enabled);
      const match = /^(\d{1,2}) (\d{1,2}) \* \* \*$/.exec(config.schedule.trim());
      if (match) {
        // Cron fits the "daily at HH:MM" shape -> show it in the daily preset.
        setScheduleMode('daily');
        setDailyHour(String(Number(match[2])).padStart(2, '0'));
        setDailyMinute(String(Number(match[1])).padStart(2, '0'));
      } else {
        setScheduleMode('cron');
        setCronExpr(config.schedule.trim());
      }
    }).catch(console.error);
    loadCustomTools();
    loadSkills();

    // Load tools and preferred tools together
    Promise.all([api.getToolStatus(), api.getPreferredTools()])
      .then(([status, saved]) => {
        // Sort: installed tools first
        const sorted = [...status.tools].sort((a, b) => {
          if (a.installed === b.installed) return 0;
          return a.installed ? -1 : 1;
        });
        setAllTools(sorted);

        // null = never set before, default to all installed tools
        if (saved === null) {
          setPreferredTools(status.installed);
        } else {
          setPreferredTools(saved);
        }
      })
      .catch(console.error);
  }, []);

  const loadPathStatus = async () => {
    try {
      const status = await api.getCentralRepoPathStatus();
      setPath(status.current_path);
      setPathUsesDefault(status.uses_default);
      setPathWarning(status.warning);
    } catch (error) {
      console.error('Failed to load central repo path:', error);
    }
  };

  const loadCustomTools = async () => {
    try {
      const tools = await api.getCustomTools();
      setCustomTools(tools);
    } catch (error) {
      console.error('Failed to load custom tools:', error);
    }
  };

  const handleOpenFolder = async () => {
    if (path) {
      try {
        await revealItemInDir(path);
      } catch (error) {
        message.error(String(error));
      }
    }
  };

  const openPathPreview = async (nextPath: string) => {
    setPathActionLoading(true);
    try {
      const preview = await api.previewCentralRepoPath(nextPath);
      setPathPreview(preview);
      setSelectedMigrations(preview.migration_candidates.map((item) => item.skill_id));
      setSelectedRepairs(preview.repair_candidates.map((item) => item.skill_id));
      setSelectedAdoptions(preview.unmanaged_detected.map((item) => item.relative_path));
    } catch (error) {
      message.error(String(error));
    } finally {
      setPathActionLoading(false);
    }
  };

  const handleChooseCentralPath = async () => {
    try {
      const selected = await open({
        directory: true,
        multiple: false,
      });
      if (typeof selected === 'string') {
        await openPathPreview(selected);
      }
    } catch (error) {
      message.error(String(error));
    }
  };

  const handleRestoreDefaultPath = async () => {
    try {
      const defaultPath = await api.getDefaultCentralRepoPath();
      await openPathPreview(defaultPath);
    } catch (error) {
      message.error(String(error));
    }
  };

  const refreshAfterCentralRepoChange = async () => {
    await Promise.all([
      loadPathStatus(),
      loadCentralRepoPath(),
      loadSkills(),
      loadToolStatus(),
    ]);
    await refreshTrayMenu();
  };

  const handleApplyPathPreview = async () => {
    if (!pathPreview) {
      return;
    }
    setPathActionLoading(true);
    try {
      const repairExistingSkillPaths = Object.fromEntries(
        pathPreview.repair_candidates
          .filter((item) => selectedRepairs.includes(item.skill_id))
          .map((item) => [item.skill_id, item.detected_relative_path]),
      );
      const result = await api.applyCentralRepoPathChange(pathPreview.resolved_path, {
        adoptDetectedSkillPaths: selectedAdoptions,
        repairExistingSkillPaths,
        migrateExistingSkillIds: selectedMigrations,
        useDefaultPath: pathPreview.requested_is_default,
        resyncEnabledTools: true,
      });
      await refreshAfterCentralRepoChange();
      setPathPreview(null);
      if (result.warnings.length > 0) {
        message.warning(t('skills.globalDir.appliedWithWarnings', { count: result.warnings.length }));
      } else {
        message.success(t('skills.globalDir.applied'));
      }
    } catch (error) {
      message.error(String(error));
    } finally {
      setPathActionLoading(false);
    }
  };

  const handleScanCentralRepo = async () => {
    setPathActionLoading(true);
    try {
      const result = await api.scanCentralRepo();
      setScanResult(result);
      setSelectedScanRepairs(result.repair_candidates.map((item) => item.skill_id));
      setSelectedScanAdoptions(result.unmanaged_detected.map((item) => item.relative_path));
    } catch (error) {
      message.error(String(error));
    } finally {
      setPathActionLoading(false);
    }
  };

  const handleApplyScanResult = async () => {
    if (!scanResult) {
      return;
    }
    setPathActionLoading(true);
    try {
      for (const repair of scanResult.repair_candidates) {
        if (selectedScanRepairs.includes(repair.skill_id)) {
          await api.repairCentralRepoSkill(repair.skill_id, repair.detected_relative_path);
        }
      }
      if (selectedScanAdoptions.length > 0) {
        await api.adoptCentralRepoSkills(selectedScanAdoptions);
      }
      await refreshAfterCentralRepoChange();
      setScanResult(null);
      message.success(t('skills.globalDir.scanApplied'));
    } catch (error) {
      message.error(String(error));
    } finally {
      setPathActionLoading(false);
    }
  };

  const handleToolToggle = (toolKey: string, checked: boolean) => {
    setPreferredTools((prev) =>
      checked ? [...prev, toolKey] : prev.filter((k) => k !== toolKey)
    );
  };

  const handleShowInTrayChange = async (checked: boolean) => {
    setShowInTray(checked);
    try {
      await api.setShowSkillsInTray(checked);
      await refreshTrayMenu();
    } catch (error) {
      message.error(String(error));
      setShowInTray(!checked); // Revert on error
    }
  };

  // Sort tools: installed built-in > custom tools > not installed built-in
  const sortedTools = React.useMemo(() => {
    const customKeys = new Set(customTools.map(c => c.key));
    const installedBuiltin = allTools.filter(t => t.installed && !customKeys.has(t.key));
    const customToolItems = allTools.filter(t => customKeys.has(t.key));
    const notInstalledBuiltin = allTools.filter(t => !t.installed && !customKeys.has(t.key));
    return [...installedBuiltin, ...customToolItems, ...notInstalledBuiltin];
  }, [allTools, customTools]);

  const effectiveSchedule = React.useMemo(() => {
    return scheduleMode === 'daily'
      ? `${dailyMinute} ${dailyHour} * * *`
      : cronExpr.trim();
  }, [scheduleMode, dailyHour, dailyMinute, cronExpr]);

  // Fetch the next 10 trigger times from the backend cron engine when the
  // preview modal opens.
  const handleOpenPreview = async () => {
    setPreviewModalOpen(true);
    setPreviewLoading(true);
    setPreviewTimes([]);
    setPreviewError(null);
    try {
      const times = await api.previewAutoUpdateSchedule(effectiveSchedule, 10);
      setPreviewTimes(times);
    } catch (error) {
      setPreviewError(String(error));
    } finally {
      setPreviewLoading(false);
    }
  };

  const handleSave = async () => {
    setLoading(true);
    try {
      await api.setGitCacheCleanupDays(cleanupDays);
      await api.setPreferredTools(preferredTools);
      await api.setLimitAddMoreToPreferredTools(limitAddMoreToPreferredTools);
      await api.setDefaultViewMode(defaultViewMode);
      await api.setAutoUpdate({
        enabled: autoUpdateEnabled,
        schedule: effectiveSchedule,
      });
      await loadToolStatus(); // Refresh global store
      onDefaultViewModeApply?.(defaultViewMode);
      onToolMenuPreferencesChange?.({
        preferredTools,
        limitAddMoreToPreferredTools,
      });
      message.success(t('common.success'));
      onClose();
    } catch (error) {
      message.error(String(error));
    } finally {
      setLoading(false);
    }
  };

  const handleClearCache = async () => {
    setClearingCache(true);
    try {
      const count = await api.clearGitCache();
      message.success(t('skills.status.gitCacheCleared', { count }));
    } catch (error) {
      message.error(String(error));
    } finally {
      setClearingCache(false);
    }
  };

  const handleOpenCacheFolder = async () => {
    try {
      const cachePath = await api.getGitCachePath();
      await revealItemInDir(cachePath);
    } catch (error) {
      message.error(String(error));
    }
  };

  const handleAddCustomTool = async (values: {
    key: string;
    displayName: string;
    relativeSkillsDir: string;
    forceCopy?: boolean;
  }) => {
    setAddingTool(true);
    try {
      // Check if the skills path exists
      const pathExists = await api.checkCustomToolPath(values.relativeSkillsDir);

      if (!pathExists) {
        // Prompt user to create the directory
        Modal.confirm({
          title: t('skills.customToolSettings.pathNotExist'),
          content: t('skills.customToolSettings.pathNotExistMessage', { path: `~/${values.relativeSkillsDir.replace(/^~\//, '')}` }),
          okText: t('skills.customToolSettings.createPath'),
          cancelText: t('common.cancel'),
          onOk: async () => {
            try {
              await api.createCustomToolPath(values.relativeSkillsDir);
              await doAddCustomTool(values);
            } catch (error) {
              message.error(String(error));
            }
          },
        });
        setAddingTool(false);
        return;
      }

      await doAddCustomTool(values);
    } catch (error) {
      message.error(String(error));
      setAddingTool(false);
    }
  };

  const doAddCustomTool = async (values: {
    key: string;
    displayName: string;
    relativeSkillsDir: string;
    forceCopy?: boolean;
    iconUrl?: string;
  }) => {
    try {
      // Derive detectDir from skillsDir by taking the parent directory
      const parts = values.relativeSkillsDir.replace(/\/$/, '').split('/');
      const relativeDetectDir = parts.length > 1 ? parts.slice(0, -1).join('/') : values.relativeSkillsDir;

      await api.addCustomTool(
        values.key,
        values.displayName,
        values.relativeSkillsDir,
        relativeDetectDir,
        values.forceCopy,
        values.iconUrl
      );
      message.success(t('common.success'));
      form.resetFields();
      setShowAddCustomModal(false);
      await loadCustomTools();
      // Refresh tool status to include new custom tool
      await loadToolStatus(); // Update global store
      const status = await api.getToolStatus();
      const sorted = [...status.tools].sort((a, b) => {
        if (a.installed === b.installed) return 0;
        return a.installed ? -1 : 1;
      });
      setAllTools(sorted);
    } catch (error) {
      message.error(String(error));
    } finally {
      setAddingTool(false);
    }
  };

  const handleRemoveCustomTool = async (key: string) => {
    try {
      await api.removeCustomTool(key);
      message.success(t('common.success'));
      await loadCustomTools();
      // Refresh tool status
      await loadToolStatus(); // Update global store
      const status = await api.getToolStatus();
      const sorted = [...status.tools].sort((a, b) => {
        if (a.installed === b.installed) return 0;
        return a.installed ? -1 : 1;
      });
      setAllTools(sorted);
    } catch (error) {
      message.error(String(error));
    }
  };

  const expectedConfirmText = t('skills.clearAll.confirmText');

  const handleClearAllSkills = async () => {
    if (clearAllConfirmText !== expectedConfirmText) {
      message.error(t('skills.clearAll.confirmMismatch'));
      return;
    }
    setClearingAll(true);
    try {
      // Delete all managed skills one by one
      for (const skill of skills) {
        await api.deleteManagedSkill(skill.id, { deleteSourceFiles: false });
      }
      await loadSkills();
      message.success(t('skills.clearAll.success'));
      setShowClearAllModal(false);
      setClearAllConfirmText('');
    } catch (error) {
      message.error(String(error));
    } finally {
      setClearingAll(false);
    }
  };

  return (
    <Modal
      title={t('skills.settings')}
      open={isOpen}
      onCancel={onClose}
      footer={null}
      width={STANDARD_FORM_MODAL_WIDTH}
    >
      <div className={styles.section}>
        <div className={styles.labelArea}>
          <label className={styles.label}>{t('skills.skillsStoragePath')}</label>
        </div>
        <div className={styles.inputArea}>
          <div className={styles.pathRow}>
            <span className={styles.pathText}>{path}</span>
            {pathUsesDefault && (
              <span className={styles.pathTag}>{t('skills.globalDir.defaultTag')}</span>
            )}
            {supportsLocalFolderReveal && (
              <Tooltip title={t('skills.globalDir.openFolder')}>
                <Button
                  type="text"
                  size="small"
                  className={styles.pathIconButton}
                  icon={<FolderOpenOutlined />}
                  aria-label={t('skills.globalDir.openFolder')}
                  onClick={handleOpenFolder}
                />
              </Tooltip>
            )}
          </div>
          <Space size="small" wrap className={styles.pathActions}>
            <Button
              size="small"
              className={styles.pathActionButton}
              icon={<SwapOutlined />}
              loading={pathActionLoading && !pathPreview && !scanResult}
              onClick={handleChooseCentralPath}
            >
              {t('skills.globalDir.change')}
            </Button>
            <Button
              size="small"
              className={styles.pathActionButton}
              disabled={pathUsesDefault}
              onClick={handleRestoreDefaultPath}
            >
              {t('skills.globalDir.restoreDefault')}
            </Button>
            <Button
              size="small"
              className={styles.pathActionButton}
              icon={<ReloadOutlined />}
              onClick={handleScanCentralRepo}
              loading={pathActionLoading && !pathPreview && !scanResult}
            >
              {t('skills.globalDir.scan')}
            </Button>
          </Space>
          {pathWarning && (
            <InlineNotice
              className={styles.inlineAlert}
              type="warning"
              title={pathWarning}
            />
          )}
          <p className={styles.hint}>{t('skills.skillsStorageHint')}</p>
        </div>
      </div>

      {supportsTray && (
        <div className={styles.section}>
          <div className={styles.labelArea}>
            <label className={styles.label}>{t('skills.showInTray')}</label>
          </div>
          <div className={styles.inputArea}>
            <AppSwitch
              checked={showInTray}
              onChange={handleShowInTrayChange}
              ariaLabel={t('skills.showInTray')}
            />
            <p className={styles.hint}>{t('skills.showInTrayHint')}</p>
          </div>
        </div>
      )}

      <div className={styles.section}>
        <div className={styles.labelArea}>
          <label className={styles.label}>{t('skills.defaultViewMode')}</label>
        </div>
        <div className={styles.inputArea}>
          <Radio.Group
            value={defaultViewMode}
            onChange={(event) => setDefaultViewMode(event.target.value as SkillViewMode)}
          >
            <Radio value="flat">{t('skills.viewFlat')}</Radio>
            <Radio value="grouped">{t('skills.viewGrouped')}</Radio>
          </Radio.Group>
          <p className={styles.hint}>{t('skills.defaultViewModeHint')}</p>
        </div>
      </div>

      <div className={styles.section}>
        <div className={styles.labelArea}>
          <label className={styles.label}>{t('skills.autoUpdate.enabled')}</label>
        </div>
        <div className={styles.inputArea}>
          <AppSwitch
            checked={autoUpdateEnabled}
            onChange={setAutoUpdateEnabled}
            ariaLabel={t('skills.autoUpdate.enabled')}
          />
          <p className={styles.hint}>{t('skills.autoUpdate.enabledHint')}</p>
        </div>
      </div>

      <div className={styles.section}>
        <div className={styles.labelArea}>
          <label className={styles.label}>{t('skills.autoUpdate.schedule')}</label>
        </div>
        <div className={styles.inputArea}>
          <div className={styles.scheduleControlRow}>
            <Radio.Group
              value={scheduleMode}
              disabled={!autoUpdateEnabled}
              onChange={(event) => setScheduleMode(event.target.value)}
            >
              <Radio value="daily">{t('skills.autoUpdate.modeDaily')}</Radio>
              <Radio value="cron">{t('skills.autoUpdate.modeCron')}</Radio>
            </Radio.Group>
            {scheduleMode === 'daily' ? (
              <>
                <select
                  className={styles.timeSelect}
                  value={dailyHour}
                  disabled={!autoUpdateEnabled}
                  onChange={(e) => setDailyHour(e.target.value)}
                  aria-label={t('skills.autoUpdate.hour')}
                >
                  {HOUR_OPTIONS.map((h) => (
                    <option key={h} value={h}>{h}</option>
                  ))}
                </select>
                <span className={styles.timeColon} aria-hidden="true">:</span>
                <select
                  className={styles.timeSelect}
                  value={dailyMinute}
                  disabled={!autoUpdateEnabled}
                  onChange={(e) => setDailyMinute(e.target.value)}
                  aria-label={t('skills.autoUpdate.minute')}
                >
                  {MINUTE_OPTIONS.map((m) => (
                    <option key={m} value={m}>{m}</option>
                  ))}
                </select>
              </>
            ) : (
              <input
                className={styles.cronInput}
                value={cronExpr}
                placeholder="0 9 * * *"
                spellCheck={false}
                disabled={!autoUpdateEnabled}
                onChange={(e) => setCronExpr(e.target.value)}
              />
            )}
            <Button
              size="small"
              icon={<ClockCircleOutlined />}
              onClick={handleOpenPreview}
              disabled={!autoUpdateEnabled}
              className={styles.previewButton}
            >
              {t('skills.autoUpdate.preview')}
            </Button>
          </div>
          <p className={styles.hint}>
            {scheduleMode === 'daily'
              ? t('skills.autoUpdate.dailyHint')
              : t('skills.autoUpdate.cronHint')}
          </p>
        </div>
      </div>

      {cardColumnSetting !== undefined && cardColumnOptions && onCardColumnSettingChange && (
        <div className={styles.section}>
          <div className={styles.labelArea}>
            <label className={styles.label}>{t('common.cardColumns')}</label>
          </div>
          <div className={styles.inputArea}>
            <select
              className={styles.selectControl}
              value={String(cardColumnSetting)}
              onChange={(event) => onCardColumnSettingChange(parseManagementGridColumnSetting(event.target.value))}
            >
              {cardColumnOptions.map((option) => (
                <option key={option} value={String(option)}>
                  {option === 'auto'
                    ? t('common.cardColumnsAuto')
                    : t('common.cardColumnsCount', { count: option })}
                </option>
              ))}
            </select>
          </div>
        </div>
      )}

      <div className={styles.section}>
        <div className={styles.labelArea}>
          <label className={styles.label}>{t('skills.preferredTools')}</label>
        </div>
        <div className={styles.inputArea}>
          <div className={styles.toolList}>
            {sortedTools.map((tool) => {
              const customTool = customTools.find(c => c.key === tool.key);
              const isCustomTool = !!customTool;
              const isDisabled = !tool.installed && !isCustomTool;
              return (
                <div key={tool.key} className={styles.toolItem}>
                  <Tooltip title={tool.skills_dir}>
                    <Checkbox
                      checked={preferredTools.includes(tool.key)}
                      onChange={(e) => handleToolToggle(tool.key, e.target.checked)}
                      disabled={isDisabled}
                    >
                      <span className={styles.toolItemLabel}>
                        <ToolIcon toolKey={tool.key} label={tool.label} size={14} iconUrl={tool.icon_url ?? undefined} />
                        {tool.label}
                      </span>
                    </Checkbox>
                  </Tooltip>
                  {isCustomTool && (
                    <Button
                      type="text"
                      size="small"
                      icon={<DeleteOutlined />}
                      danger
                      onClick={() => handleRemoveCustomTool(tool.key)}
                    />
                  )}
                </div>
              );
            })}
            <Button
              type="dashed"
              size="small"
              icon={<PlusOutlined />}
              onClick={() => setShowAddCustomModal(true)}
            >
              {t('skills.customToolSettings.add')}
            </Button>
          </div>
          <p className={styles.hint}>{t('skills.preferredToolsHint')}</p>
          <div className={styles.inlineOption}>
            <AppSwitch
              checked={limitAddMoreToPreferredTools}
              onChange={setLimitAddMoreToPreferredTools}
              ariaLabel={t('skills.limitAddMoreToPreferredTools')}
            />
            <span className={styles.optionLabel}>{t('skills.limitAddMoreToPreferredTools')}</span>
          </div>
          <p className={styles.hint}>{t('skills.limitAddMoreToPreferredToolsHint')}</p>
        </div>
      </div>

      <div className={styles.section}>
        <div className={styles.labelArea}>
          <label className={styles.label}>{t('skills.gitCacheCleanupDays')}</label>
        </div>
        <div className={styles.inputArea}>
          <Space size="small">
            <InputNumber
              min={0}
              max={365}
              value={cleanupDays}
              onChange={(v) => setCleanupDays(v || 0)}
              style={{ width: 120 }}
            />
            <Button
              type="link"
              size="small"
              icon={<DeleteOutlined />}
              onClick={handleClearCache}
              loading={clearingCache}
            >
              {t('skills.cleanNow')}
            </Button>
            <Button
              type="link"
              size="small"
              icon={<FolderOpenOutlined />}
              onClick={handleOpenCacheFolder}
            />
          </Space>
          <p className={styles.hint}>{t('skills.gitCacheCleanupHint')}</p>
        </div>
      </div>

      <div className={styles.section}>
        <div className={styles.labelArea}>
          <label className={styles.label}>{t('skills.gitCacheTtlSecs')}</label>
        </div>
        <div className={styles.inputArea}>
          <InputNumber
            min={0}
            max={3600}
            value={ttlSecs}
            onChange={(v) => setTtlSecs(v || 0)}
            style={{ width: 120 }}
          />
          <p className={styles.hint}>{t('skills.gitCacheTtlHint')}</p>
        </div>
      </div>

      <div className={styles.section}>
        <div className={styles.labelArea}>
          <label className={styles.label}>{t('skills.clearAll.title')}</label>
        </div>
        <div className={styles.inputArea}>
          <Button
            danger
            icon={<ClearOutlined />}
            onClick={() => setShowClearAllModal(true)}
            disabled={skills.length === 0}
          >
            {t('skills.clearAll.button')}
          </Button>
          <p className={styles.hint}>{t('skills.clearAll.hint')}</p>
        </div>
      </div>

      <div className={styles.footer}>
        <Button onClick={onClose}>{t('common.cancel')}</Button>
        <Button type="primary" onClick={handleSave} loading={loading}>
          {t('common.save')}
        </Button>
      </div>

      {showAddCustomModal && (
        <Modal
          title={t('skills.customToolSettings.addTitle')}
          open={showAddCustomModal}
          onCancel={() => setShowAddCustomModal(false)}
          footer={null}
        >
        <Form form={form} layout="vertical" onFinish={handleAddCustomTool} initialValues={{ forceCopy: false }}>
          <Form.Item
            name="key"
            label={t('skills.customToolSettings.key')}
            rules={[
              { required: true, message: t('skills.customToolSettings.keyRequired') },
              { pattern: /^[a-z][a-z0-9_]*$/, message: t('skills.customToolSettings.keyHint') },
            ]}
          >
            <Input placeholder="my_tool" />
          </Form.Item>
          <Form.Item
            name="displayName"
            label={t('skills.customToolSettings.displayName')}
            rules={[{ required: true, message: t('skills.customToolSettings.displayNameRequired') }]}
          >
            <Input placeholder="My Tool" />
          </Form.Item>
          <Form.Item
            name="relativeSkillsDir"
            label={t('skills.customToolSettings.skillsDir')}
            rules={[{ required: true, message: t('skills.customToolSettings.skillsDirRequired') }]}
            extra={t('skills.customToolSettings.skillsDirHint')}
          >
            <Input placeholder="~/.mytool/skills" />
          </Form.Item>
          <Form.Item
            name="iconUrl"
            label={t('skills.customToolSettings.iconUrl')}
            rules={[
              {
                validator: (_, value: string) => {
                  const trimmed = (value ?? '').trim();
                  if (!trimmed || trimmed.startsWith('http://') || trimmed.startsWith('https://')) {
                    return Promise.resolve();
                  }
                  return Promise.reject(new Error(t('skills.customToolSettings.iconUrlInvalid')));
                },
              },
            ]}
            extra={t('skills.customToolSettings.iconUrlHint')}
          >
            <Input placeholder="https://example.com/icon.png" />
          </Form.Item>
          <div style={{ display: 'flex', alignItems: 'flex-start', marginBottom: 24 }}>
            <label style={{ width: 100, flexShrink: 0, paddingTop: 5 }}>{t('skills.customToolSettings.syncMode')}</label>
            <div style={{ flex: 1 }}>
              <Form.Item name="forceCopy" noStyle>
                <Radio.Group>
                  <Radio value={false}>{t('skills.customToolSettings.syncModeAuto')}</Radio>
                  <Radio value={true}>{t('skills.customToolSettings.syncModeCopy')}</Radio>
                </Radio.Group>
              </Form.Item>
              <Form.Item noStyle shouldUpdate={(prev, cur) => prev.forceCopy !== cur.forceCopy}>
                {({ getFieldValue }) => (
                  <div style={{ fontSize: 12, color: '#888', marginTop: 4 }}>
                    {getFieldValue('forceCopy')
                      ? t('skills.customToolSettings.syncModeCopyHint')
                      : t('skills.customToolSettings.syncModeAutoHint')}
                  </div>
                )}
              </Form.Item>
            </div>
          </div>
          <div style={{ textAlign: 'right' }}>
            <Space>
              <Button onClick={() => setShowAddCustomModal(false)}>{t('common.cancel')}</Button>
              <Button type="primary" htmlType="submit" loading={addingTool}>{t('common.add')}</Button>
            </Space>
          </div>
        </Form>
      </Modal>
      )}

      <Modal
        title={t('skills.globalDir.previewTitle')}
        open={!!pathPreview}
        onCancel={() => setPathPreview(null)}
        onOk={handleApplyPathPreview}
        okText={t('skills.globalDir.apply')}
        cancelText={t('common.cancel')}
        confirmLoading={pathActionLoading}
        okButtonProps={{
          disabled: !pathPreview?.can_apply || !!pathPreview?.migration_conflicts.length,
        }}
        width={680}
      >
        {pathPreview && (
          <div className={styles.previewBody}>
            <div className={styles.pathCompare}>
              <div>
                <span className={styles.previewLabel}>{t('skills.globalDir.currentPath')}</span>
                <span className={styles.previewPath}>{pathPreview.current_path}</span>
              </div>
              <div>
                <span className={styles.previewLabel}>{t('skills.globalDir.targetPath')}</span>
                <span className={styles.previewPath}>{pathPreview.resolved_path}</span>
              </div>
            </div>

            {pathPreview.blocking_errors.length > 0 && (
              <InlineNotice
                type="error"
                title={t('skills.globalDir.blockingErrors')}
                description={pathPreview.blocking_errors.join('\n')}
              />
            )}
            {pathPreview.root_skill_warning && (
              <InlineNotice type="warning" title={pathPreview.root_skill_warning} />
            )}
            {pathPreview.path_warnings.map((warning) => (
              <InlineNotice key={warning} type="warning" title={warning} />
            ))}

            <div className={styles.summaryGrid}>
              <div>
                <span>{t('skills.globalDir.detectedCount')}</span>
                <strong>{pathPreview.detected_skills.length}</strong>
              </div>
              <div>
                <span>{t('skills.globalDir.migrationCount')}</span>
                <strong>{pathPreview.migration_candidates.length}</strong>
              </div>
              <div>
                <span>{t('skills.globalDir.unmanagedCount')}</span>
                <strong>{pathPreview.unmanaged_detected.length}</strong>
              </div>
              <div>
                <span>{t('skills.globalDir.repairCount')}</span>
                <strong>{pathPreview.repair_candidates.length}</strong>
              </div>
            </div>

            {pathPreview.conflicts.length > 0 && (
              <div className={styles.listPanel}>
                <div className={styles.listTitle}>{t('skills.globalDir.conflicts')}</div>
                {pathPreview.conflicts.map((conflict) => (
                  <div
                    key={`${conflict.name}:${conflict.paths.join('|')}`}
                    className={styles.listItem}
                  >
                    <strong>{conflict.name}</strong>
                    <span className={styles.pathSmall}>{conflict.reason}</span>
                    <span className={styles.pathSmall}>{conflict.paths.join(', ')}</span>
                  </div>
                ))}
              </div>
            )}

            {pathPreview.migration_conflicts.length > 0 && (
              <div className={styles.listPanel}>
                <div className={styles.listTitle}>{t('skills.globalDir.migrationConflicts')}</div>
                {pathPreview.migration_conflicts.map((conflict) => (
                  <div
                    key={`${conflict.name}:${conflict.paths.join('|')}`}
                    className={styles.listItem}
                  >
                    <strong>{conflict.name}</strong>
                    <span className={styles.pathSmall}>{conflict.reason}</span>
                    <span className={styles.pathSmall}>{conflict.paths.join(', ')}</span>
                  </div>
                ))}
              </div>
            )}

            {pathPreview.migration_candidates.length > 0 && (
              <div className={styles.listPanel}>
                <div className={styles.listTitle}>{t('skills.globalDir.migrationItems')}</div>
                <Checkbox.Group
                  className={styles.checkList}
                  value={selectedMigrations}
                  onChange={(values) => setSelectedMigrations(values.map(String))}
                  options={pathPreview.migration_candidates.map((item) => ({
                    value: item.skill_id,
                    label: (
                      <span className={styles.checkLabel}>
                        <strong>{item.name}</strong>
                        <span className={styles.pathSmall}>{item.relative_path}</span>
                      </span>
                    ),
                  }))}
                />
              </div>
            )}

            {pathPreview.repair_candidates.length > 0 && (
              <div className={styles.listPanel}>
                <div className={styles.listTitle}>{t('skills.globalDir.repairItems')}</div>
                <Checkbox.Group
                  className={styles.checkList}
                  value={selectedRepairs}
                  onChange={(values) => setSelectedRepairs(values.map(String))}
                  options={pathPreview.repair_candidates.map((item) => ({
                    value: item.skill_id,
                    label: (
                      <span className={styles.checkLabel}>
                        <strong>{item.name}</strong>
                        <span className={styles.pathSmall}>
                          {item.current_relative_path} -&gt; {item.detected_relative_path}
                        </span>
                      </span>
                    ),
                  }))}
                />
              </div>
            )}

            {pathPreview.unmanaged_detected.length > 0 && (
              <div className={styles.listPanel}>
                <div className={styles.listTitle}>{t('skills.globalDir.adoptItems')}</div>
                <Checkbox.Group
                  className={styles.checkList}
                  value={selectedAdoptions}
                  onChange={(values) => setSelectedAdoptions(values.map(String))}
                  options={pathPreview.unmanaged_detected.map((item) => ({
                    value: item.relative_path,
                    label: (
                      <span className={styles.checkLabel}>
                        <strong>{item.name}</strong>
                        <span className={styles.pathSmall}>{item.relative_path}</span>
                      </span>
                    ),
                  }))}
                />
              </div>
            )}

            {pathPreview.affected_targets.length > 0 && (
              <InlineNotice
                type="info"
                title={t('skills.globalDir.resyncHint', { count: pathPreview.affected_targets.length })}
              />
            )}
          </div>
        )}
      </Modal>

      <Modal
        title={t('skills.globalDir.scanTitle')}
        open={!!scanResult}
        onCancel={() => setScanResult(null)}
        onOk={handleApplyScanResult}
        okText={t('skills.globalDir.applyScan')}
        cancelText={t('common.cancel')}
        confirmLoading={pathActionLoading}
        okButtonProps={{ disabled: !!scanResult?.conflicts.length }}
        width={640}
      >
        {scanResult && (
          <div className={styles.previewBody}>
            <div className={styles.pathCompare}>
              <div>
                <span className={styles.previewLabel}>{t('skills.globalDir.currentPath')}</span>
                <span className={styles.previewPath}>{scanResult.central_path}</span>
              </div>
            </div>
            {scanResult.root_skill_warning && (
              <InlineNotice type="warning" title={scanResult.root_skill_warning} />
            )}
            {scanResult.conflicts.length > 0 && (
              <InlineNotice
                type="error"
                title={t('skills.globalDir.conflicts')}
                description={scanResult.conflicts.map((item) => `${item.name}: ${item.paths.join(', ')}`).join('\n')}
              />
            )}
            <div className={styles.summaryGrid}>
              <div>
                <span>{t('skills.globalDir.detectedCount')}</span>
                <strong>{scanResult.detected_skills.length}</strong>
              </div>
              <div>
                <span>{t('skills.globalDir.unmanagedCount')}</span>
                <strong>{scanResult.unmanaged_detected.length}</strong>
              </div>
              <div>
                <span>{t('skills.globalDir.repairCount')}</span>
                <strong>{scanResult.repair_candidates.length}</strong>
              </div>
            </div>

            {scanResult.repair_candidates.length > 0 && (
              <div className={styles.listPanel}>
                <div className={styles.listTitle}>{t('skills.globalDir.repairItems')}</div>
                <Checkbox.Group
                  className={styles.checkList}
                  value={selectedScanRepairs}
                  onChange={(values) => setSelectedScanRepairs(values.map(String))}
                  options={scanResult.repair_candidates.map((item) => ({
                    value: item.skill_id,
                    label: (
                      <span className={styles.checkLabel}>
                        <strong>{item.name}</strong>
                        <span className={styles.pathSmall}>
                          {item.current_relative_path} -&gt; {item.detected_relative_path}
                        </span>
                      </span>
                    ),
                  }))}
                />
              </div>
            )}

            {scanResult.unmanaged_detected.length > 0 && (
              <div className={styles.listPanel}>
                <div className={styles.listTitle}>{t('skills.globalDir.adoptItems')}</div>
                <Checkbox.Group
                  className={styles.checkList}
                  value={selectedScanAdoptions}
                  onChange={(values) => setSelectedScanAdoptions(values.map(String))}
                  options={scanResult.unmanaged_detected.map((item) => ({
                    value: item.relative_path,
                    label: (
                      <span className={styles.checkLabel}>
                        <strong>{item.name}</strong>
                        <span className={styles.pathSmall}>{item.relative_path}</span>
                      </span>
                    ),
                  }))}
                />
              </div>
            )}

            {scanResult.unmanaged_detected.length === 0 && scanResult.repair_candidates.length === 0 && (
              <InlineNotice type="success" title={t('skills.globalDir.scanEmpty')} />
            )}
          </div>
        )}
      </Modal>

      <Modal
        title={t('skills.clearAll.modalTitle')}
        open={showClearAllModal}
        onCancel={() => {
          setShowClearAllModal(false);
          setClearAllConfirmText('');
        }}
        footer={null}
        width={450}
      >
        <div style={{ marginBottom: 16 }}>
          <p>{t('skills.clearAll.modalMessage', { count: skills.length })}</p>
          <p style={{ color: '#ff4d4f', fontWeight: 500 }}>
            {t('skills.clearAll.modalWarning')}
          </p>
        </div>
        <div style={{ marginBottom: 16 }}>
          <p style={{ marginBottom: 8 }}>
            {t('skills.clearAll.inputPrompt', { text: expectedConfirmText })}
          </p>
          <Input
            value={clearAllConfirmText}
            onChange={(e) => setClearAllConfirmText(e.target.value)}
            placeholder={expectedConfirmText}
          />
        </div>
        <div style={{ textAlign: 'right' }}>
          <Space>
            <Button onClick={() => {
              setShowClearAllModal(false);
              setClearAllConfirmText('');
            }}>
              {t('common.cancel')}
            </Button>
            <Button
              type="primary"
              danger
              onClick={handleClearAllSkills}
              loading={clearingAll}
              disabled={clearAllConfirmText !== expectedConfirmText}
            >
              {t('skills.clearAll.confirm')}
            </Button>
          </Space>
        </div>
      </Modal>

      <Modal
        title={t('skills.autoUpdate.previewTitle')}
        open={previewModalOpen}
        onCancel={() => setPreviewModalOpen(false)}
        footer={null}
        width={440}
      >
        <div className={styles.previewBody}>
          {previewLoading ? (
            <div className={styles.previewHint}>{t('skills.autoUpdate.previewLoading')}</div>
          ) : previewError ? (
            <div className={styles.previewError}>{previewError}</div>
          ) : previewTimes.length > 0 ? (
            <ul className={styles.previewList}>
              {previewTimes.map((time, i) => (
                <li key={i} className={styles.previewItem}>{time}</li>
              ))}
            </ul>
          ) : (
            <div className={styles.previewHint}>{t('skills.autoUpdate.previewEmpty')}</div>
          )}
        </div>
      </Modal>
    </Modal>
  );
};
