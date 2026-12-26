/**
 * Shared Skills/MCP sync scope picker for SSH and WSL sync modals.
 *
 * Lets the user sync all managed items, only selected items, or every item
 * except the selected ones. Skills and MCP share the same picker UI and only
 * differ in their data source and kind-specific copy.
 */

import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { Button, Checkbox, Input, Select, Space, Spin, Tag, Typography } from '@/ui';
import { SearchOutlined } from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import { getManagedSkills, getSkillGroups } from '@/features/coding/skills/services/skillsApi';
import { getMcpGroups, listMcpServers } from '@/features/coding/mcp/services/mcpApi';
import type { SyncScopeMode } from '@/types/sshsync';
import {
  SKILLS_GROUP_FILTER_ALL,
  SKILLS_GROUP_FILTER_UNGROUPED,
  applyBatchSkillIdsSelection,
  buildMcpPickerData,
  buildSkillPickerData,
  computeEffectiveSkillSyncCount,
  filterScopeItemsForPicker,
  toggleSkillIdsSelection,
} from '@/features/settings/utils/skillsSyncFilter';
import type {
  SyncScopeGroupOption,
  SyncScopePickerData,
  SyncScopePickerItem,
} from '@/features/settings/utils/skillsSyncFilter';
import styles from './SyncScopePanel.module.less';

const { Text } = Typography;

export type SyncScopeKind = 'skills' | 'mcp';

export interface SyncScopePanelProps {
  kind: SyncScopeKind;
  /** Whether the hosting modal is open; refreshes items and groups on open. */
  open: boolean;
  /** Disabled while the outer sync switch is off. */
  disabled: boolean;
  mode: SyncScopeMode;
  selectedIds: string[];
  saving: boolean;
  onChange: (nextMode: SyncScopeMode, nextIds: string[]) => Promise<void>;
}

const loadSkillPickerData = async (): Promise<SyncScopePickerData> => {
  const [managedSkills, groupRecords] = await Promise.all([getManagedSkills(), getSkillGroups()]);
  return buildSkillPickerData(managedSkills, groupRecords);
};

const loadMcpPickerData = async (): Promise<SyncScopePickerData> => {
  const [servers, groups] = await Promise.all([listMcpServers(), getMcpGroups()]);
  return buildMcpPickerData(servers, groups);
};

export interface SyncScopeTabLabelProps {
  kind: SyncScopeKind;
  mode: SyncScopeMode;
  selectedCount: number;
}

/** Tab label with the current mode/count tag, shared by Skills and MCP tabs. */
export const SyncScopeTabLabel: React.FC<SyncScopeTabLabelProps> = ({
  kind,
  mode,
  selectedCount,
}) => {
  const { t } = useTranslation();
  const tabLabel =
    kind === 'skills'
      ? t('settings.syncScope.skills.tabLabel')
      : t('settings.syncScope.mcp.tabLabel');
  const tagLabel =
    mode === 'include'
      ? t('settings.syncScope.tabTagInclude', { count: selectedCount })
      : mode === 'exclude'
        ? t('settings.syncScope.tabTagExclude', { count: selectedCount })
        : t('settings.syncScope.tabTagAll');

  return (
    <Space size={4}>
      <span>{tabLabel}</span>
      <Tag color={mode === 'all' ? 'default' : 'blue'} style={{ marginRight: 0 }}>
        {tagLabel}
      </Tag>
    </Space>
  );
};

const SyncScopePanel: React.FC<SyncScopePanelProps> = ({
  kind,
  open,
  disabled,
  mode,
  selectedIds,
  saving,
  onChange,
}) => {
  const { t } = useTranslation();

  const [items, setItems] = useState<SyncScopePickerItem[]>([]);
  const [groupOptions, setGroupOptions] = useState<SyncScopeGroupOption[]>([]);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [reloadToken, setReloadToken] = useState(0);
  const [searchQuery, setSearchQuery] = useState('');
  const [groupFilter, setGroupFilter] = useState<string>(SKILLS_GROUP_FILTER_ALL);

  useEffect(() => {
    if (!open) {
      return;
    }

    let cancelled = false;
    const loadPickerData = async () => {
      setLoading(true);
      setLoadError(null);
      try {
        const data = kind === 'skills' ? await loadSkillPickerData() : await loadMcpPickerData();
        if (cancelled) {
          return;
        }
        setItems(data.items);
        setGroupOptions(data.groupOptions);
      } catch (error) {
        if (cancelled) {
          return;
        }
        setLoadError(error instanceof Error ? error.message : String(error));
      } finally {
        if (!cancelled) {
          setLoading(false);
        }
      }
    };

    void loadPickerData();
    return () => {
      cancelled = true;
    };
  }, [kind, open, reloadToken]);

  // Reset a stale group filter if the selected group no longer exists.
  useEffect(() => {
    if (groupFilter === SKILLS_GROUP_FILTER_ALL || groupFilter === SKILLS_GROUP_FILTER_UNGROUPED) {
      return;
    }
    if (
      !loading &&
      !loadError &&
      !groupOptions.some((option) => option.value === groupFilter)
    ) {
      setGroupFilter(SKILLS_GROUP_FILTER_ALL);
    }
  }, [groupFilter, groupOptions, loading, loadError]);

  const scopeText = useMemo(() => {
    if (kind === 'skills') {
      return {
        modeHintAll: t('settings.syncScope.skills.modeHintAll'),
        modeHintInclude: t('settings.syncScope.skills.modeHintInclude'),
        modeHintExclude: t('settings.syncScope.skills.modeHintExclude'),
        nextSyncHint: t('settings.syncScope.skills.nextSyncHint'),
        searchPlaceholder: t('settings.syncScope.skills.searchPlaceholder'),
        emptyNoItems: t('settings.syncScope.skills.emptyNoItems'),
        loadFailed: t('settings.syncScope.skills.loadFailed'),
      };
    }
    return {
      modeHintAll: t('settings.syncScope.mcp.modeHintAll'),
      modeHintInclude: t('settings.syncScope.mcp.modeHintInclude'),
      modeHintExclude: t('settings.syncScope.mcp.modeHintExclude'),
      nextSyncHint: t('settings.syncScope.mcp.nextSyncHint'),
      searchPlaceholder: t('settings.syncScope.mcp.searchPlaceholder'),
      emptyNoItems: t('settings.syncScope.mcp.emptyNoItems'),
      loadFailed: t('settings.syncScope.mcp.loadFailed'),
    };
  }, [kind, t]);

  const existingIds = useMemo(() => new Set(items.map((item) => item.id)), [items]);
  const selectedIdSet = useMemo(() => new Set(selectedIds), [selectedIds]);

  const filteredItems = useMemo(
    () => filterScopeItemsForPicker(items, searchQuery, groupFilter),
    [items, searchQuery, groupFilter],
  );

  const syncCountSummary = useMemo(
    () => computeEffectiveSkillSyncCount(items, mode, selectedIds),
    [items, mode, selectedIds],
  );

  const visibleSelectedCount = useMemo(
    () => filteredItems.filter((item) => selectedIdSet.has(item.id)).length,
    [filteredItems, selectedIdSet],
  );

  const handleModeChange = useCallback(
    (value: string | number) => {
      if (disabled) {
        return;
      }
      const nextMode = value as SyncScopeMode;
      if (nextMode === mode) {
        return;
      }
      void onChange(nextMode, selectedIds);
    },
    [disabled, mode, onChange, selectedIds],
  );

  const handleToggleItem = useCallback(
    (itemId: string) => {
      if (disabled) {
        return;
      }
      const nextIds = toggleSkillIdsSelection(selectedIds, itemId, existingIds);
      void onChange(mode, nextIds);
    },
    [disabled, existingIds, mode, onChange, selectedIds],
  );

  const handleBatchSelect = useCallback(
    (select: boolean) => {
      if (disabled) {
        return;
      }
      const visibleIds = filteredItems.map((item) => item.id);
      const nextIds = applyBatchSkillIdsSelection(selectedIds, visibleIds, select, existingIds);
      void onChange(mode, nextIds);
    },
    [disabled, existingIds, filteredItems, mode, onChange, selectedIds],
  );

  const handleRetry = useCallback(() => {
    setReloadToken((current) => current + 1);
  }, []);

  const renderModeHint = () => {
    if (mode === 'include') {
      return scopeText.modeHintInclude;
    }
    if (mode === 'exclude') {
      return scopeText.modeHintExclude;
    }
    return scopeText.modeHintAll;
  };

  const selectionAreaDisabled = disabled || loading;
  const canSelectVisible = filteredItems.length > 0 && visibleSelectedCount < filteredItems.length;
  const canDeselectVisible = visibleSelectedCount > 0;

  return (
    <div>
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          flexWrap: 'wrap',
          gap: 8,
        }}
      >
        <SegmentedTabs<SyncScopeMode>
          value={mode}
          ariaLabel={t('settings.syncScope.customScopeSwitchLabel')}
          onChange={handleModeChange}
          disabled={disabled}
          options={[
            { label: t('settings.syncScope.modeAll'), value: 'all' },
            { label: t('settings.syncScope.modeInclude'), value: 'include' },
            { label: t('settings.syncScope.modeExclude'), value: 'exclude' },
          ]}
        />
        <div
          style={{
            display: 'inline-flex',
            alignItems: 'center',
            gap: 6,
            minHeight: 22,
          }}
        >
          {saving ? (
            <span
              title={t('settings.syncScope.saving')}
              style={{ display: 'inline-flex', alignItems: 'center' }}
            >
              <Spin size="small" />
            </span>
          ) : null}
          {loading ? (
            <Spin size="small" />
          ) : loadError ? null : (
            <Text type="secondary" style={{ fontSize: 12, whiteSpace: 'nowrap' }}>
              {t('settings.syncScope.syncCountSummary', {
                synced: syncCountSummary.syncedCount,
                total: syncCountSummary.totalCount,
              })}
            </Text>
          )}
        </div>
      </div>

      <Text
        type="secondary"
        style={{
          display: 'block',
          fontSize: 12,
          lineHeight: 1.5,
          marginTop: 4,
        }}
      >
        {mode === 'all'
          ? renderModeHint()
          : `${renderModeHint()} ${scopeText.nextSyncHint}`}
      </Text>

      {loadError ? (
        <InlineNotice
          type="error"
          title={scopeText.loadFailed}
          description={loadError}
          action={
            <Button size="small" onClick={handleRetry}>
              {t('settings.syncScope.retry')}
            </Button>
          }
          style={{ marginTop: 12 }}
        />
      ) : null}

      {mode !== 'all' && !loadError ? (
        <div style={{ marginTop: 12 }}>
          <div
            style={{
              display: 'flex',
              alignItems: 'center',
              gap: 8,
              flexWrap: 'wrap',
              marginBottom: 8,
            }}
          >
            <Input
              allowClear
              value={searchQuery}
              onChange={(event) => setSearchQuery(event.target.value)}
              disabled={disabled}
              prefix={<SearchOutlined style={{ color: 'var(--color-text-tertiary)' }} />}
              placeholder={scopeText.searchPlaceholder}
              aria-label={scopeText.searchPlaceholder}
              style={{ flex: 1, minWidth: 160 }}
            />
            <Select
              value={groupFilter}
              onChange={setGroupFilter}
              disabled={disabled || loading}
              style={{ minWidth: 140 }}
              options={[
                { value: SKILLS_GROUP_FILTER_ALL, label: t('settings.syncScope.groupFilterAll') },
                ...groupOptions.map((group) => ({ value: group.value, label: group.label })),
                {
                  value: SKILLS_GROUP_FILTER_UNGROUPED,
                  label: t('settings.syncScope.groupFilterUngrouped'),
                },
              ]}
            />
            <Button
              size="small"
              disabled={selectionAreaDisabled || !canSelectVisible}
              onClick={() => handleBatchSelect(true)}
            >
              {t('settings.syncScope.selectVisible')}
            </Button>
            <Button
              size="small"
              disabled={selectionAreaDisabled || !canDeselectVisible}
              onClick={() => handleBatchSelect(false)}
            >
              {t('settings.syncScope.deselectVisible')}
            </Button>
          </div>

          <div className={styles.list}>
            {loading ? (
              <div style={{ display: 'flex', justifyContent: 'center', padding: '24px 0' }}>
                <Spin size="small" />
              </div>
            ) : filteredItems.length === 0 ? (
              <div className={styles.empty}>
                {items.length === 0
                  ? scopeText.emptyNoItems
                  : t('settings.syncScope.emptyNoMatches')}
              </div>
            ) : (
              filteredItems.map((item) => {
                const checked = selectedIdSet.has(item.id);
                const rowClassName = [
                  styles.row,
                  checked ? styles.rowSelected : '',
                  disabled ? styles.rowDisabled : '',
                ]
                  .filter(Boolean)
                  .join(' ');

                return (
                  <div
                    key={item.id}
                    role="checkbox"
                    aria-checked={checked}
                    aria-disabled={disabled}
                    tabIndex={disabled ? -1 : 0}
                    className={rowClassName}
                    onClick={() => handleToggleItem(item.id)}
                    onKeyDown={(event) => {
                      if (event.target !== event.currentTarget) {
                        return;
                      }
                      if (event.key === ' ' || event.key === 'Enter') {
                        event.preventDefault();
                        handleToggleItem(item.id);
                      }
                    }}
                  >
                    <span
                      onClick={(event) => event.stopPropagation()}
                      style={{ display: 'inline-flex', marginTop: 1 }}
                    >
                      <Checkbox
                        checked={checked}
                        disabled={disabled}
                        tabIndex={-1}
                        onChange={() => handleToggleItem(item.id)}
                      />
                    </span>
                    <div style={{ flex: 1, minWidth: 0 }}>
                      <div
                        style={{
                          display: 'flex',
                          alignItems: 'center',
                          flexWrap: 'wrap',
                          gap: 6,
                        }}
                      >
                        <Text style={{ fontSize: 13, fontWeight: 500 }}>{item.name}</Text>
                        {item.typeBadge ? (
                          <Tag style={{ marginInlineEnd: 0, fontSize: 11, lineHeight: '18px' }}>
                            {item.typeBadge}
                          </Tag>
                        ) : null}
                        {item.groupName ? (
                          <Tag style={{ marginInlineEnd: 0, fontSize: 11, lineHeight: '18px' }}>
                            {item.groupName}
                          </Tag>
                        ) : null}
                        {item.managementEnabled === false ? (
                          <Tag style={{ marginInlineEnd: 0, fontSize: 11, lineHeight: '18px' }}>
                            {t('settings.syncScope.disabledTag')}
                          </Tag>
                        ) : null}
                      </div>
                      {item.description ? (
                        <Text
                          type="secondary"
                          title={item.description}
                          style={{
                            display: 'block',
                            fontSize: 12,
                            marginTop: 2,
                            overflow: 'hidden',
                            textOverflow: 'ellipsis',
                            whiteSpace: 'nowrap',
                          }}
                        >
                          {item.description}
                        </Text>
                      ) : null}
                    </div>
                  </div>
                );
              })
            )}
          </div>
        </div>
      ) : null}
    </div>
  );
};

export default SyncScopePanel;
