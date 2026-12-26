import React from 'react';
import { Select, Tooltip } from '@/ui';
import {
  ChevronLeft,
  ChevronRight,
  ChevronsLeft,
  ChevronsRight,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  PLUGIN_TABLE_PAGE_SIZE_OPTIONS,
  type PluginTablePageSize,
} from '../utils/tablePagination';
import styles from './PluginTablePagination.module.less';

export interface PluginTablePaginationProps {
  page: number;
  pageCount: number;
  pageSize: PluginTablePageSize;
  startIndex: number;
  endIndex: number;
  total: number;
  selectedCount?: number;
  onPageChange: (nextPage: number) => void;
  onPageSizeChange: (nextPageSize: PluginTablePageSize) => void;
}

const PAGE_SIZE_OPTIONS = PLUGIN_TABLE_PAGE_SIZE_OPTIONS.map((size) => ({
  value: size,
  label: String(size),
}));

const PluginTablePagination: React.FC<PluginTablePaginationProps> = ({
  page,
  pageCount,
  pageSize,
  startIndex,
  endIndex,
  total,
  selectedCount = 0,
  onPageChange,
  onPageSizeChange,
}) => {
  const { t } = useTranslation();

  if (total <= 0) {
    return null;
  }

  const safePageCount = Math.max(1, pageCount);
  const isFirstPage = page <= 1;
  const isLastPage = page >= safePageCount;
  const rangeText = t('plugins.common.pagination.range', {
    start: startIndex,
    end: endIndex,
    total,
  });
  const selectedText = selectedCount > 0
    ? ` · ${t('plugins.common.pagination.selected', { count: selectedCount })}`
    : '';
  const firstPageLabel = t('plugins.common.pagination.firstPage');
  const prevPageLabel = t('plugins.common.pagination.prevPage');
  const nextPageLabel = t('plugins.common.pagination.nextPage');
  const lastPageLabel = t('plugins.common.pagination.lastPage');

  return (
    <div className={styles.root}>
      <span className={styles.info}>{`${rangeText}${selectedText}`}</span>
      <div className={styles.controls}>
        <div className={styles.pageSizeGroup}>
          <span className={styles.pageSizeLabel}>
            {t('plugins.common.pagination.rowsPerPage')}
          </span>
          <Select<PluginTablePageSize>
            size="small"
            className={styles.pageSizeSelect}
            value={pageSize}
            popupMatchSelectWidth={false}
            aria-label={t('plugins.common.pagination.rowsPerPage')}
            options={PAGE_SIZE_OPTIONS}
            onChange={onPageSizeChange}
          />
        </div>
        <span className={styles.pageIndicator}>
          {t('plugins.common.pagination.pageIndicator', {
            page,
            pageCount: safePageCount,
          })}
        </span>
        <div className={styles.navButtons}>
          <Tooltip title={firstPageLabel}>
            <button
              type="button"
              className={styles.navButton}
              aria-label={firstPageLabel}
              disabled={isFirstPage}
              onClick={() => onPageChange(1)}
            >
              <ChevronsLeft size={14} aria-hidden="true" />
            </button>
          </Tooltip>
          <Tooltip title={prevPageLabel}>
            <button
              type="button"
              className={styles.navButton}
              aria-label={prevPageLabel}
              disabled={isFirstPage}
              onClick={() => onPageChange(page - 1)}
            >
              <ChevronLeft size={14} aria-hidden="true" />
            </button>
          </Tooltip>
          <Tooltip title={nextPageLabel}>
            <button
              type="button"
              className={styles.navButton}
              aria-label={nextPageLabel}
              disabled={isLastPage}
              onClick={() => onPageChange(page + 1)}
            >
              <ChevronRight size={14} aria-hidden="true" />
            </button>
          </Tooltip>
          <Tooltip title={lastPageLabel}>
            <button
              type="button"
              className={styles.navButton}
              aria-label={lastPageLabel}
              disabled={isLastPage}
              onClick={() => onPageChange(safePageCount)}
            >
              <ChevronsRight size={14} aria-hidden="true" />
            </button>
          </Tooltip>
        </div>
      </div>
    </div>
  );
};

export default PluginTablePagination;
