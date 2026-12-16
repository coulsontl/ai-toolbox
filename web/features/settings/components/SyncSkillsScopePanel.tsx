/**
 * Shared Skills sync scope picker for SSH and WSL sync modals.
 *
 * Lets the user sync all managed Skills, only selected Skills, or every Skill
 * except the selected ones.
 */

import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { Button, Checkbox, Input, Segmented, Select, Spin, Tag, Typography } from 'antd';
import { SearchOutlined } from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import { getManagedSkills, getSkillGroups } from '@/features/coding/skills/services/skillsApi';
import type { ManagedSkill, SkillGroupRecord } from '@/features/coding/skills/types';
import type { SkillsSyncMode } from '@/types/sshsync';
import {
  SKILLS_GROUP_FILTER_ALL,
  SKILLS_GROUP_FILTER_UNGROUPED,
  applyBatchSkillIdsSelection,
  computeEffectiveSkillSyncCount,
  filterManagedSkillsForPicker,
  resolveSkillGroupName,
  toggleSkillIdsSelection,
} from '@/features/settings/utils/skillsSyncFilter';
import styles from './SyncSkillsScopePanel.module.less';

const { Text } = Typography;

export interface SyncSkillsScopePanelProps {
  /** Whether the hosting modal is open; refreshes Skills and groups on open. */
  open: boolean;
  /** Disabled while the outer sync switch is off. */
  disabled: boolean;
  mode: SkillsSyncMode;
  skillIds: string[];
  saving: boolean;
  onChange: (nextMode: SkillsSyncMode, nextSkillIds: string[]) => Promise<void>;
  /** Optional target identifier for subtle copy/attribute differences. */
  targetLabel?: 'ssh' | 'wsl';
}

const SyncSkillsScopePanel: React.FC<SyncSkillsScopePanelProps> = ({
  open,
  disabled,
  mode,
  skillIds,
  saving,
  onChange,
}) => {
  const { t } = useTranslation();

  const [skills, setSkills] = useState<ManagedSkill[]>([]);
  const [groups, setGroups] = useState<SkillGroupRecord[]>([]);
  const [skillsLoading, setSkillsLoading] = useState(false);
  const [skillsLoadError, setSkillsLoadError] = useState<string | null>(null);
  const [reloadToken, setReloadToken] = useState(0);
  const [searchQuery, setSearchQuery] = useState('');
  const [groupFilter, setGroupFilter] = useState<string>(SKILLS_GROUP_FILTER_ALL);

  useEffect(() => {
    if (!open) {
      return;
    }

    let cancelled = false;
    const loadSkills = async () => {
      setSkillsLoading(true);
      setSkillsLoadError(null);
      try {
        const [managedSkills, groupRecords] = await Promise.all([
          getManagedSkills(),
          getSkillGroups(),
        ]);
        if (cancelled) {
          return;
        }
        setSkills(managedSkills);
        setGroups(groupRecords);
      } catch (error) {
        if (cancelled) {
          return;
        }
        setSkillsLoadError(error instanceof Error ? error.message : String(error));
      } finally {
        if (!cancelled) {
          setSkillsLoading(false);
        }
      }
    };

    void loadSkills();
    return () => {
      cancelled = true;
    };
  }, [open, reloadToken]);

  const sortedGroups = useMemo(
    () =>
      [...groups].sort(
        (left, right) => left.sort_index - right.sort_index || left.name.localeCompare(right.name),
      ),
    [groups],
  );

  const groupsById = useMemo(
    () => new Map(sortedGroups.map((group) => [group.id, group.name] as const)),
    [sortedGroups],
  );

  // Reset a stale group filter if the selected group no longer exists.
  useEffect(() => {
    if (groupFilter === SKILLS_GROUP_FILTER_ALL || groupFilter === SKILLS_GROUP_FILTER_UNGROUPED) {
      return;
    }
    if (!skillsLoading && !skillsLoadError && !groupsById.has(groupFilter)) {
      setGroupFilter(SKILLS_GROUP_FILTER_ALL);
    }
  }, [groupFilter, groupsById, skillsLoading, skillsLoadError]);

  const existingIds = useMemo(() => new Set(skills.map((skill) => skill.id)), [skills]);

  const selectedSkillIdSet = useMemo(() => new Set(skillIds), [skillIds]);

  const filteredSkills = useMemo(
    () => filterManagedSkillsForPicker(skills, groupsById, searchQuery, groupFilter),
    [skills, groupsById, searchQuery, groupFilter],
  );

  const syncCountSummary = useMemo(
    () => computeEffectiveSkillSyncCount(skills, mode, skillIds),
    [skills, mode, skillIds],
  );

  const visibleSelectedCount = useMemo(
    () => filteredSkills.filter((skill) => selectedSkillIdSet.has(skill.id)).length,
    [filteredSkills, selectedSkillIdSet],
  );

  const handleModeChange = useCallback(
    (value: string | number) => {
      if (disabled) {
        return;
      }
      const nextMode = value as SkillsSyncMode;
      if (nextMode === mode) {
        return;
      }
      void onChange(nextMode, skillIds);
    },
    [disabled, mode, onChange, skillIds],
  );

  const handleToggleSkill = useCallback(
    (skillId: string) => {
      if (disabled) {
        return;
      }
      const nextIds = toggleSkillIdsSelection(skillIds, skillId, existingIds);
      void onChange(mode, nextIds);
    },
    [disabled, existingIds, mode, onChange, skillIds],
  );

  const handleBatchSelect = useCallback(
    (select: boolean) => {
      if (disabled) {
        return;
      }
      const visibleIds = filteredSkills.map((skill) => skill.id);
      const nextIds = applyBatchSkillIdsSelection(skillIds, visibleIds, select, existingIds);
      void onChange(mode, nextIds);
    },
    [disabled, existingIds, filteredSkills, mode, onChange, skillIds],
  );

  const handleRetry = useCallback(() => {
    setReloadToken((current) => current + 1);
  }, []);

  const renderModeHint = () => {
    if (mode === 'include') {
      return t('settings.syncSkills.modeHintInclude');
    }
    if (mode === 'exclude') {
      return t('settings.syncSkills.modeHintExclude');
    }
    return t('settings.syncSkills.modeHintAll');
  };

  const selectionAreaDisabled = disabled || skillsLoading;
  const canSelectVisible = filteredSkills.length > 0 && visibleSelectedCount < filteredSkills.length;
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
        <Segmented
          value={mode}
          onChange={handleModeChange}
          disabled={disabled}
          options={[
            { label: t('settings.syncSkills.modeAll'), value: 'all' },
            { label: t('settings.syncSkills.modeInclude'), value: 'include' },
            { label: t('settings.syncSkills.modeExclude'), value: 'exclude' },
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
              title={t('settings.syncSkills.saving')}
              style={{ display: 'inline-flex', alignItems: 'center' }}
            >
              <Spin size="small" />
            </span>
          ) : null}
          {skillsLoading ? (
            <Spin size="small" />
          ) : skillsLoadError ? null : (
            <Text type="secondary" style={{ fontSize: 12, whiteSpace: 'nowrap' }}>
              {t('settings.syncSkills.syncCountSummary', {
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
        {mode === 'all' ? renderModeHint() : `${renderModeHint()} ${t('settings.syncSkills.nextSyncHint')}`}
      </Text>

      {skillsLoadError ? (
        <InlineNotice
          type="error"
          title={t('settings.syncSkills.loadFailed')}
          description={skillsLoadError}
          action={
            <Button size="small" onClick={handleRetry}>
              {t('settings.syncSkills.retry')}
            </Button>
          }
          style={{ marginTop: 12 }}
        />
      ) : null}

      {mode !== 'all' && !skillsLoadError ? (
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
              placeholder={t('settings.syncSkills.searchPlaceholder')}
              aria-label={t('settings.syncSkills.searchPlaceholder')}
              style={{ flex: 1, minWidth: 160 }}
            />
            <Select
              value={groupFilter}
              onChange={setGroupFilter}
              disabled={disabled || skillsLoading}
              style={{ minWidth: 140 }}
              options={[
                { value: SKILLS_GROUP_FILTER_ALL, label: t('settings.syncSkills.groupFilterAll') },
                ...sortedGroups.map((group) => ({ value: group.id, label: group.name })),
                {
                  value: SKILLS_GROUP_FILTER_UNGROUPED,
                  label: t('settings.syncSkills.groupFilterUngrouped'),
                },
              ]}
            />
            <Button
              size="small"
              disabled={selectionAreaDisabled || !canSelectVisible}
              onClick={() => handleBatchSelect(true)}
            >
              {t('settings.syncSkills.selectVisible')}
            </Button>
            <Button
              size="small"
              disabled={selectionAreaDisabled || !canDeselectVisible}
              onClick={() => handleBatchSelect(false)}
            >
              {t('settings.syncSkills.deselectVisible')}
            </Button>
          </div>

          <div className={styles.list}>
            {skillsLoading ? (
              <div style={{ display: 'flex', justifyContent: 'center', padding: '24px 0' }}>
                <Spin size="small" />
              </div>
            ) : filteredSkills.length === 0 ? (
              <div className={styles.empty}>
                {skills.length === 0
                  ? t('settings.syncSkills.emptyNoSkills')
                  : t('settings.syncSkills.emptyNoMatches')}
              </div>
            ) : (
              filteredSkills.map((skill) => {
                const checked = selectedSkillIdSet.has(skill.id);
                const groupName = resolveSkillGroupName(skill, groupsById);
                const rowClassName = [
                  styles.row,
                  checked ? styles.rowSelected : '',
                  disabled ? styles.rowDisabled : '',
                ]
                  .filter(Boolean)
                  .join(' ');

                return (
                  <div
                    key={skill.id}
                    role="checkbox"
                    aria-checked={checked}
                    aria-disabled={disabled}
                    tabIndex={disabled ? -1 : 0}
                    className={rowClassName}
                    onClick={() => handleToggleSkill(skill.id)}
                    onKeyDown={(event) => {
                      if (event.target !== event.currentTarget) {
                        return;
                      }
                      if (event.key === ' ' || event.key === 'Enter') {
                        event.preventDefault();
                        handleToggleSkill(skill.id);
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
                        onChange={() => handleToggleSkill(skill.id)}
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
                        <Text style={{ fontSize: 13, fontWeight: 500 }}>{skill.name}</Text>
                        {groupName ? (
                          <Tag style={{ marginInlineEnd: 0, fontSize: 11, lineHeight: '18px' }}>
                            {groupName}
                          </Tag>
                        ) : null}
                        {!skill.management_enabled ? (
                          <Tag style={{ marginInlineEnd: 0, fontSize: 11, lineHeight: '18px' }}>
                            {t('settings.syncSkills.disabledTag')}
                          </Tag>
                        ) : null}
                      </div>
                      {skill.description ? (
                        <Text
                          type="secondary"
                          title={skill.description}
                          style={{
                            display: 'block',
                            fontSize: 12,
                            marginTop: 2,
                            overflow: 'hidden',
                            textOverflow: 'ellipsis',
                            whiteSpace: 'nowrap',
                          }}
                        >
                          {skill.description}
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

export default SyncSkillsScopePanel;
