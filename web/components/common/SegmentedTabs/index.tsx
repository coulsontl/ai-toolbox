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
  const buttonRefs = React.useRef<Array<HTMLButtonElement | null>>([]);
  const enabledOptionIndexes = options.reduce<number[]>((indexes, option, index) => {
    if (!disabled && !option.disabled) {
      indexes.push(index);
    }
    return indexes;
  }, []);
  const activeOptionIndex = options.findIndex((option) => option.value === value);
  const isActiveOptionFocusable =
    activeOptionIndex >= 0 && !disabled && !options[activeOptionIndex].disabled;
  const tabbableOptionIndex = isActiveOptionFocusable
    ? activeOptionIndex
    : (enabledOptionIndexes[0] ?? -1);

  const handleKeyDown = (
    event: React.KeyboardEvent<HTMLButtonElement>,
    currentIndex: number,
  ) => {
    if (disabled) {
      return;
    }

    const currentEnabledIndex = enabledOptionIndexes.indexOf(currentIndex);
    if (currentEnabledIndex === -1) {
      return;
    }

    let nextEnabledIndex: number | undefined;
    switch (event.key) {
      case 'ArrowLeft':
        nextEnabledIndex =
          enabledOptionIndexes[
            (currentEnabledIndex - 1 + enabledOptionIndexes.length) % enabledOptionIndexes.length
          ];
        break;
      case 'ArrowRight':
        nextEnabledIndex =
          enabledOptionIndexes[(currentEnabledIndex + 1) % enabledOptionIndexes.length];
        break;
      case 'Home':
        nextEnabledIndex = enabledOptionIndexes[0];
        break;
      case 'End':
        nextEnabledIndex = enabledOptionIndexes[enabledOptionIndexes.length - 1];
        break;
      default:
        return;
    }

    if (nextEnabledIndex === undefined) {
      return;
    }

    event.preventDefault();
    const nextOption = options[nextEnabledIndex];
    buttonRefs.current[nextEnabledIndex]?.focus();
    if (value !== nextOption.value) {
      onChange(nextOption.value);
    }
  };

  return (
    <div
      className={joinClassNames(styles.track, block && styles.trackBlock, className)}
      role={role}
      aria-label={ariaLabel}
      aria-disabled={disabled || undefined}
      title={title}
      style={style}
    >
      {options.map((option, index) => {
        const isActive = value === option.value;
        return (
          <button
            key={option.value}
            ref={(node) => {
              buttonRefs.current[index] = node;
            }}
            type="button"
            role={isTabList ? 'tab' : 'radio'}
            aria-selected={isTabList ? isActive : undefined}
            aria-checked={isTabList ? undefined : isActive}
            title={option.title}
            tabIndex={index === tabbableOptionIndex ? 0 : -1}
            disabled={disabled || option.disabled}
            className={joinClassNames(styles.item, isActive && styles.itemActive)}
            onKeyDown={(event) => handleKeyDown(event, index)}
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
