import React from 'react';
import { Checkbox, Input, Spin, Tooltip } from 'antd';
import {
  ChevronLeft,
  CircleAlert,
  Plus,
  RefreshCw,
  Search,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import type { CustomChannelFetchedModel } from '@/services';
import { filterFetchedCustomChannelModels } from '../utils/customChannelHelpers';
import styles from './CustomChannelModals.module.less';

interface ChannelFetchedModelsPanelProps {
  models: CustomChannelFetchedModel[];
  /** IDs already in the draft channel; those rows disable their checkbox. */
  existingIds: ReadonlySet<string>;
  selection: ReadonlySet<string>;
  search: string;
  onlyMissing: boolean;
  loading: boolean;
  error: string | null;
  /** `false` until one fetch finished, so the empty state can say which one. */
  hasFetched: boolean;
  onSearchChange: (value: string) => void;
  onOnlyMissingChange: (value: boolean) => void;
  onToggle: (modelId: string, checked: boolean) => void;
  /** Select every currently visible model that is not already added. */
  onSelectAll: (modelIds: string[]) => void;
  onClearSelection: () => void;
  onAddSelected: () => void;
  onRefresh: () => void;
  onCollapse: () => void;
}

/**
 * Right-hand “fetched models” panel shared by the channel editor and the model
 * manager. It never fetches on its own: the hosting workspace owns the request
 * state so both dialogs behave identically.
 */
const ChannelFetchedModelsPanel: React.FC<ChannelFetchedModelsPanelProps> = ({
  models,
  existingIds,
  selection,
  search,
  onlyMissing,
  loading,
  error,
  hasFetched,
  onSearchChange,
  onOnlyMissingChange,
  onToggle,
  onSelectAll,
  onClearSelection,
  onAddSelected,
  onRefresh,
  onCollapse,
}) => {
  const { t } = useTranslation();

  const visibleModels = React.useMemo(
    () => filterFetchedCustomChannelModels(models, existingIds, { search, onlyMissing }),
    [existingIds, models, onlyMissing, search],
  );

  const selectableIds = visibleModels
    .filter((model) => !existingIds.has(model.id))
    .map((model) => model.id);

  const handleAdd = () => {
    onAddSelected();
  };

  return (
    <aside className={styles.fetchedPanel}>
      <div className={styles.fetchedPanelTop}>
        <div className={styles.fetchedPanelHeader}>
          <h3 className={styles.fetchedPanelTitle}>
            {t('plugins.accounts.custom.modelsEditor.fetchTitle')}
          </h3>
          <Tooltip title={t('plugins.accounts.custom.modelsEditor.refetch')}>
            <button
              type="button"
              className={styles.rowIconButton}
              aria-label={t('plugins.accounts.custom.modelsEditor.refetch')}
              disabled={loading}
              onClick={onRefresh}
            >
              <RefreshCw size={14} aria-hidden="true" />
            </button>
          </Tooltip>
          <Tooltip title={t('plugins.accounts.custom.modelsEditor.collapse')}>
            <button
              type="button"
              className={styles.rowIconButton}
              aria-label={t('plugins.accounts.custom.modelsEditor.collapse')}
              onClick={onCollapse}
            >
              <ChevronLeft size={16} aria-hidden="true" />
            </button>
          </Tooltip>
        </div>
        <span className={styles.sectionHint}>
          {t('plugins.accounts.custom.modelsEditor.fetchHint')}
        </span>

        <Input
          allowClear
          size="small"
          value={search}
          onChange={(event) => onSearchChange(event.target.value)}
          prefix={<Search size={13} aria-hidden="true" />}
          placeholder={t('plugins.accounts.custom.modelsEditor.fetchSearch')}
        />

        <div className={styles.fetchedFilterRow}>
          <Checkbox
            checked={onlyMissing}
            onChange={(event) => onOnlyMissingChange(event.target.checked)}
          >
            {t('plugins.accounts.custom.modelsEditor.onlyMissing')}
          </Checkbox>
          <button
            type="button"
            className={styles.smallButton}
            disabled={selectableIds.length === 0}
            onClick={() => onSelectAll(selectableIds)}
          >
            {t('plugins.accounts.custom.modelsEditor.selectAll')}
          </button>
          <button
            type="button"
            className={styles.smallButton}
            disabled={selection.size === 0}
            onClick={onClearSelection}
          >
            {t('plugins.accounts.custom.modelsEditor.clearAllSelection')}
          </button>
        </div>
      </div>

      <div className={styles.fetchedPanelBody}>
        {error ? (
          <div className={styles.fetchedPanelError}>
            <div className={styles.inlineError}>
              <CircleAlert size={13} aria-hidden="true" />
              <span>
                {t('plugins.accounts.custom.modelsEditor.fetchFailed', { error })}
              </span>
            </div>
            <button type="button" className={styles.smallButton} onClick={onRefresh}>
              {t('plugins.accounts.custom.modelsEditor.retry')}
            </button>
          </div>
        ) : loading ? (
          <div className={styles.inlineLoading}>
            <Spin size="small" />
            <span>{t('plugins.accounts.custom.modelsEditor.fetching')}</span>
          </div>
        ) : models.length === 0 ? (
          <div className={styles.inlineEmpty}>
            {hasFetched
              ? t('plugins.accounts.custom.modelsEditor.fetchEmpty')
              : t('plugins.accounts.custom.modelsEditor.fetchIdle')}
          </div>
        ) : visibleModels.length === 0 ? (
          <div className={styles.inlineEmpty}>
            {t('plugins.accounts.custom.modelsEditor.fetchEmptyFiltered')}
          </div>
        ) : (
          <div className={styles.fetchedList}>
            {visibleModels.map((model) => {
              const alreadyAdded = existingIds.has(model.id);
              return (
                <label
                  key={model.id}
                  className={`${styles.fetchRow} ${
                    alreadyAdded ? styles.fetchRowDisabled : ''
                  }`}
                >
                  <Checkbox
                    checked={alreadyAdded || selection.has(model.id)}
                    disabled={alreadyAdded}
                    onChange={(event) => onToggle(model.id, event.target.checked)}
                  />
                  <span className={styles.fetchRowBody}>
                    <code className={styles.fetchRowId}>{model.id}</code>
                    {model.ownedBy ? (
                      <span className={styles.fetchRowName}>{model.ownedBy}</span>
                    ) : null}
                  </span>
                  {alreadyAdded ? (
                    <span className={styles.addedBadge}>
                      {t('plugins.accounts.custom.modelsEditor.alreadyAdded')}
                    </span>
                  ) : null}
                </label>
              );
            })}
          </div>
        )}
      </div>

      <div className={styles.fetchedPanelFooter}>
        <span className={styles.fetchCount}>
          {t('plugins.accounts.custom.modelsEditor.selectedCount', {
            count: selection.size,
          })}
        </span>
        <button
          type="button"
          className={`${styles.smallButton} ${styles.smallButtonPrimary}`}
          disabled={selection.size === 0}
          onClick={handleAdd}
        >
          <Plus size={13} aria-hidden="true" />
          <span>
            {t('plugins.accounts.custom.modelsEditor.addSelected', {
              count: selection.size,
            })}
          </span>
        </button>
        <button
          type="button"
          className={styles.smallButton}
          disabled={selection.size === 0}
          onClick={onClearSelection}
        >
          {t('plugins.accounts.custom.modelsEditor.clearSelection')}
        </button>
      </div>
    </aside>
  );
};

export default ChannelFetchedModelsPanel;
