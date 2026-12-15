import React from 'react';
import { Popover } from 'antd';
import { Check, PlusCircle, Search, X } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import styles from './ChannelFacetedFilter.module.less';

export interface FacetedFilterOption {
  value: string;
  label: string;
  count?: number;
  /** Extra text matched by the popover search box (e.g. model aliases). */
  searchText?: string;
}

interface ChannelFacetedFilterProps {
  title: string;
  options: readonly FacetedFilterOption[];
  /** Selected values. For `singleSelect`, length is 0 or 1. */
  selectedValues: readonly string[];
  onChange: (nextValues: string[]) => void;
  singleSelect?: boolean;
  searchable?: boolean;
  searchPlaceholder?: string;
  emptyText?: string;
  clearText?: string;
  selectedCountLabel?: (count: number) => string;
  /** Optional monospace styling for option labels (e.g. model IDs). */
  monospaceOptions?: boolean;
  popoverWidth?: number;
  /** Optional footer content rendered below the option list (e.g. a toggle). */
  footer?: React.ReactNode;
  /** Light active badge shown when no option is selected (e.g. external toggle). */
  extraActiveBadge?: string;
}

const DEFAULT_POPOVER_WIDTH = 220;

const ChannelFacetedFilter: React.FC<ChannelFacetedFilterProps> = ({
  title,
  options,
  selectedValues,
  onChange,
  singleSelect = false,
  searchable = true,
  searchPlaceholder,
  emptyText,
  clearText,
  selectedCountLabel,
  monospaceOptions = false,
  popoverWidth,
  footer,
  extraActiveBadge,
}) => {
  const { t } = useTranslation();
  const [open, setOpen] = React.useState(false);
  const [query, setQuery] = React.useState('');

  const selectedSet = React.useMemo(() => new Set(selectedValues), [selectedValues]);
  const isActive = selectedValues.length > 0;
  const extraBadge = isActive ? '' : extraActiveBadge?.trim() ?? '';
  const isTriggerActive = isActive || extraBadge.length > 0;

  const selectedOptions = React.useMemo(() => {
    const byValue = new Map(options.map((option) => [option.value, option]));
    return selectedValues.map((value) => ({
      value,
      label: byValue.get(value)?.label ?? value,
    }));
  }, [options, selectedValues]);

  const selectedSummary = selectedOptions.length > 2
    ? (selectedCountLabel ? selectedCountLabel(selectedOptions.length) : String(selectedOptions.length))
    : selectedOptions.map((option) => option.label).join(', ');
  const triggerAriaLabel = isActive
    ? `${title}: ${selectedSummary}`
    : extraBadge
      ? `${title}: ${extraBadge}`
      : title;

  const filteredOptions = React.useMemo(() => {
    const keyword = query.trim().toLowerCase();
    if (!keyword) {
      return options;
    }
    return options.filter((option) => (
      `${option.label} ${option.value} ${option.searchText ?? ''}`
        .toLowerCase()
        .includes(keyword)
    ));
  }, [options, query]);

  const handleOpenChange = (nextOpen: boolean) => {
    setOpen(nextOpen);
    if (!nextOpen) {
      setQuery('');
    }
  };

  const handleToggle = (value: string) => {
    if (singleSelect) {
      onChange(selectedSet.has(value) ? [] : [value]);
      return;
    }
    onChange(
      selectedSet.has(value)
        ? selectedValues.filter((entry) => entry !== value)
        : [...selectedValues, value],
    );
  };

  const content = (
    <div
      className={styles.popoverContent}
      style={{ width: popoverWidth ?? DEFAULT_POPOVER_WIDTH }}
      role="dialog"
      aria-label={title}
    >
      {searchable ? (
        <div className={styles.searchRow}>
          <Search size={13} className={styles.searchIcon} aria-hidden="true" />
          <input
            className={styles.searchInput}
            value={query}
            placeholder={searchPlaceholder ?? title}
            aria-label={searchPlaceholder ?? title}
            onChange={(event) => setQuery(event.target.value)}
          />
          {query ? (
            <button
              type="button"
              className={styles.searchClear}
              aria-label={t('common.clearSearch')}
              onClick={() => setQuery('')}
            >
              <X size={12} aria-hidden="true" />
            </button>
          ) : null}
        </div>
      ) : null}
      <div
        className={styles.optionList}
        role="listbox"
        aria-multiselectable={singleSelect ? undefined : true}
        aria-label={title}
      >
        {filteredOptions.map((option) => {
          const isSelected = selectedSet.has(option.value);
          return (
            <button
              key={option.value}
              type="button"
              role="option"
              aria-selected={isSelected}
              className={styles.optionButton}
              title={option.label}
              onClick={() => handleToggle(option.value)}
            >
              <span
                className={`${styles.checkbox}${isSelected ? ` ${styles.checkboxChecked}` : ''}`}
                aria-hidden="true"
              >
                {isSelected ? <Check size={11} /> : null}
              </span>
              <span
                className={`${styles.optionLabel}${monospaceOptions ? ` ${styles.optionLabelMono}` : ''}`}
              >
                {option.label}
              </span>
              {typeof option.count === 'number' ? (
                <span className={styles.optionCount}>{option.count}</span>
              ) : null}
            </button>
          );
        })}
        {filteredOptions.length === 0 ? (
          <div className={styles.emptyText}>{emptyText ?? t('common.noData')}</div>
        ) : null}
      </div>
      {footer ? (
        <>
          <div className={styles.footerDivider} />
          <div className={styles.footerList}>{footer}</div>
        </>
      ) : null}
      {isActive ? (
        <>
          <div className={styles.footerDivider} />
          <button
            type="button"
            className={styles.footerButton}
            onClick={() => onChange([])}
          >
            {clearText ?? title}
          </button>
        </>
      ) : null}
    </div>
  );

  return (
    <Popover
      trigger="click"
      placement="bottomLeft"
      arrow={false}
      open={open}
      onOpenChange={handleOpenChange}
      rootClassName={styles.popoverRoot}
      content={content}
    >
      <button
        type="button"
        className={`${styles.trigger}${isTriggerActive ? ` ${styles.triggerActive}` : ''}`}
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-label={triggerAriaLabel}
        title={title}
      >
        <PlusCircle size={13} className={styles.triggerIcon} aria-hidden="true" />
        <span>{title}</span>
        {isActive ? (
          <>
            <span className={styles.triggerDivider} aria-hidden="true" />
            {selectedOptions.length > 2 ? (
              <span
                className={styles.triggerBadge}
                title={selectedOptions.map((option) => option.label).join(' · ')}
              >
                {selectedCountLabel
                  ? selectedCountLabel(selectedOptions.length)
                  : selectedOptions.length}
              </span>
            ) : (
              selectedOptions.map((option) => (
                <span
                  key={option.value}
                  className={styles.triggerBadge}
                  title={option.label}
                >
                  {option.label}
                </span>
              ))
            )}
          </>
        ) : extraBadge ? (
          <>
            <span className={styles.triggerDivider} aria-hidden="true" />
            <span className={styles.triggerBadge} title={extraBadge}>
              {extraBadge}
            </span>
          </>
        ) : null}
      </button>
    </Popover>
  );
};

export default ChannelFacetedFilter;
