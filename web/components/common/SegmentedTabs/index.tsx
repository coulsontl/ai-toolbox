import React from 'react';
import styles from './SegmentedTabs.module.less';

export interface SegmentedTabsOption<TValue extends string | number = string> {
  value: TValue;
  label: React.ReactNode;
  icon?: React.ReactNode;
  /** Optional compact numeric/short count badge rendered after the label. */
  count?: React.ReactNode;
  disabled?: boolean;
  title?: string;
}

export interface SegmentedTabsProps<TValue extends string | number = string> {
  value: TValue;
  options: ReadonlyArray<SegmentedTabsOption<TValue>>;
  onChange: (value: TValue) => void;
  ariaLabel?: string;
  /** `radiogroup` (default) for setting/filter choices; `tablist` for tab switches. */
  role?: 'radiogroup' | 'tablist';
  /** Stretch options equally to fill the container width (e.g. inside modal forms). */
  block?: boolean;
  disabled?: boolean;
  className?: string;
  style?: React.CSSProperties;
  title?: string;
}

const joinClassNames = (...classNames: Array<string | false | null | undefined>) =>
  classNames.filter(Boolean).join(' ');

/**
 * Compact segmented switch shared across setting rows, toolbars and filters.
 *
 * The track relies on a slightly darker mixed surface instead of an outer
 * border, and the selected option floats on a raised surface with a soft
 * shadow, matching the compact Magpie control scale.
 */
export function SegmentedTabs<TValue extends string | number = string>({
  value,
  options,
  onChange,
  ariaLabel,
  role = 'radiogroup',
  block = false,
  disabled,
  className,
  style,
  title,
}: SegmentedTabsProps<TValue>) {
  const isTabList = role === 'tablist';

  return (
    <div
      className={joinClassNames(styles.track, block && styles.trackBlock, className)}
      role={role}
      aria-label={ariaLabel}
      aria-disabled={disabled || undefined}
      title={title}
      style={style}
    >
      {options.map((option) => {
        const isActive = value === option.value;
        return (
          <button
            key={option.value}
            type="button"
            role={isTabList ? 'tab' : 'radio'}
            aria-selected={isTabList ? isActive : undefined}
            aria-checked={isTabList ? undefined : isActive}
            title={option.title}
            disabled={disabled || option.disabled}
            className={joinClassNames(styles.item, isActive && styles.itemActive)}
            onClick={() => {
              if (value !== option.value) {
                onChange(option.value);
              }
            }}
          >
            {option.icon ? (
              <span className={styles.icon} aria-hidden="true">
                {option.icon}
              </span>
            ) : null}
            <span className={styles.label}>{option.label}</span>
            {option.count !== undefined && option.count !== null ? (
              <span className={styles.count}>{option.count}</span>
            ) : null}
          </button>
        );
      })}
    </div>
  );
}

export default SegmentedTabs;
