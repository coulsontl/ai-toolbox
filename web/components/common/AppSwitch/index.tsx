import React from 'react';
import styles from './AppSwitch.module.less';

export type AppSwitchSize = 'md' | 'sm';

export interface AppSwitchProps {
  checked?: boolean;
  onChange?: (checked: boolean, event: React.MouseEvent<HTMLButtonElement>) => void;
  /** `md` is the 32×19 default; `sm` is the 28×16 compact scale. */
  size?: AppSwitchSize;
  disabled?: boolean;
  /** Blocks clicks and shows a lightweight spinner inside the thumb. */
  loading?: boolean;
  ariaLabel?: string;
  ariaLabelledBy?: string;
  ariaDescribedBy?: string;
  id?: string;
  title?: string;
  className?: string;
  style?: React.CSSProperties;
}

const joinClassNames = (...classNames: Array<string | false | null | undefined>) =>
  classNames.filter(Boolean).join(' ');

/**
 * Compact switch shared by settings rows and compact toolbars.
 *
 * The active track uses the AI Toolbox brand primary, while the off track
 * relies on theme CSS variables so light and dark modes stay balanced.
 */
export function AppSwitch({
  checked = false,
  onChange,
  size = 'md',
  disabled = false,
  loading = false,
  ariaLabel,
  ariaLabelledBy,
  ariaDescribedBy,
  id,
  title,
  className,
  style,
}: AppSwitchProps) {
  const handleClick = (event: React.MouseEvent<HTMLButtonElement>) => {
    if (disabled || loading) {
      return;
    }
    onChange?.(!checked, event);
  };

  return (
    <button
      id={id}
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={ariaLabel}
      aria-labelledby={ariaLabelledBy}
      aria-describedby={ariaDescribedBy}
      aria-busy={loading || undefined}
      title={title}
      disabled={disabled || loading}
      className={joinClassNames(
        styles.switch,
        size === 'sm' ? styles.sm : styles.md,
        checked && styles.checked,
        loading && styles.loading,
        disabled && styles.disabled,
        className,
      )}
      style={style}
      onClick={handleClick}
    >
      <span className={styles.thumb} aria-hidden="true">
        {loading ? <span className={styles.spinner} /> : null}
      </span>
    </button>
  );
}

export default AppSwitch;
