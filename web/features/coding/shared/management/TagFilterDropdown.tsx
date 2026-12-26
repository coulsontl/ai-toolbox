import React from 'react';
import { Popover } from 'antd';
import { Check, PlusCircle } from 'lucide-react';
import { AppSearchInput } from '@/components/common/AppInput';
import styles from './TagFilterDropdown.module.less';

export interface TagFilterOption {
  value: string;
  label: string;
  count: number;
}

export interface TagFilterDropdownLabels {
  filterLabel: string;
  searchPlaceholder: string;
  clearSearch: string;
  noMatch: string;
  clearFilter: string;
  selectedCount: (count: number) => string;
}

export interface TagFilterDropdownProps {
  options: TagFilterOption[];
  selected: string[];
  onToggle: (value: string) => void;
  onClear: () => void;
  labels: TagFilterDropdownLabels;
}

/**
 * Faceted tag filter shared by the MCP and Skills toolbars: a dashed 26px
 * trigger with selected badges that opens a searchable multi-select option
 * list. Selection stays AND; the untagged sentinel stays mutually exclusive
 * with concrete tags (handled by each page's toggle callback).
 */
export const TagFilterDropdown: React.FC<TagFilterDropdownProps> = ({
  options,
  selected,
  onToggle,
  onClear,
  labels,
}) => {
  const [open, setOpen] = React.useState(false);
  const [query, setQuery] = React.useState('');

  const selectedSet = React.useMemo(() => new Set(selected), [selected]);
  const selectedBadges = React.useMemo(
    () => options.filter((option) => selectedSet.has(option.value)),
    [options, selectedSet],
  );
  const visibleOptions = React.useMemo(() => {
    const keyword = query.trim().toLowerCase();
    if (!keyword) return options;
    return options.filter((option) => option.label.toLowerCase().includes(keyword));
  }, [options, query]);

  const handleOpenChange = (nextOpen: boolean) => {
    setOpen(nextOpen);
    if (!nextOpen) {
      setQuery('');
    }
  };

  return (
    <Popover
      trigger="click"
      placement="bottomLeft"
      arrow={false}
      open={open}
      onOpenChange={handleOpenChange}
      content={(
        <div className={styles.popover}>
          <AppSearchInput
            value={query}
            onChange={setQuery}
            placeholder={labels.searchPlaceholder}
            ariaLabel={labels.searchPlaceholder}
            clearLabel={labels.clearSearch}
            className={styles.search}
          />
          <div className={styles.list} role="listbox" aria-multiselectable aria-label={labels.filterLabel}>
            {visibleOptions.map((option) => {
              const isSelected = selectedSet.has(option.value);
              return (
                <button
                  key={option.value}
                  type="button"
                  role="option"
                  aria-selected={isSelected}
                  className={styles.option}
                  onClick={() => onToggle(option.value)}
                >
                  <span
                    className={`${styles.checkbox}${isSelected ? ` ${styles.checkboxChecked}` : ''}`}
                    aria-hidden="true"
                  >
                    {isSelected && <Check size={12} />}
                  </span>
                  <span className={styles.optionLabel}>{option.label}</span>
                  <span className={styles.count}>{option.count}</span>
                </button>
              );
            })}
            {visibleOptions.length === 0 && (
              <div className={styles.empty}>{labels.noMatch}</div>
            )}
            {selected.length > 0 && (
              <>
                {visibleOptions.length > 0 && <div className={styles.separator} />}
                <button type="button" className={styles.clear} onClick={onClear}>
                  {labels.clearFilter}
                </button>
              </>
            )}
          </div>
        </div>
      )}
    >
      <button
        type="button"
        className={styles.trigger}
        aria-haspopup="dialog"
        aria-expanded={open}
        title={labels.filterLabel}
      >
        <PlusCircle size={14} aria-hidden="true" />
        <span>{labels.filterLabel}</span>
        {selectedBadges.length > 0 && (
          <>
            <span className={styles.divider} aria-hidden="true" />
            {selectedBadges.length > 2
              ? (
                <span className={styles.badge}>
                  {labels.selectedCount(selectedBadges.length)}
                </span>
              )
              : selectedBadges.map((badge) => (
                <span key={badge.value} className={styles.badge}>{badge.label}</span>
              ))}
          </>
        )}
      </button>
    </Popover>
  );
};

export default TagFilterDropdown;
