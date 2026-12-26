import React from 'react';
import styles from './AppButton.module.less';

export type AppButtonVariant = 'default' | 'primary' | 'subtle' | 'ghost' | 'danger';
export type AppButtonSize = 'sm' | 'md' | 'lg';

export interface AppButtonProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: AppButtonVariant;
  size?: AppButtonSize;
  icon?: React.ReactNode;
  loading?: boolean;
  block?: boolean;
}

export interface AppIconButtonProps extends React.ButtonHTMLAttributes<HTMLButtonElement> {
  icon: React.ReactNode;
  size?: 'sm' | 'md';
  variant?: 'ghost' | 'default';
  danger?: boolean;
  loading?: boolean;
}

const joinClassNames = (...classNames: Array<string | false | null | undefined>) =>
  classNames.filter(Boolean).join(' ');

const BUTTON_VARIANT_CLASS: Record<AppButtonVariant, string> = {
  default: styles.default,
  primary: styles.primary,
  subtle: styles.subtle,
  ghost: styles.ghost,
  danger: styles.danger,
};

const BUTTON_SIZE_CLASS: Record<AppButtonSize, string> = {
  sm: styles.sm,
  md: styles.md,
  lg: styles.lg,
};

/**
 * Compact shared button at the Magpie control scale.
 *
 * Sizes: sm 26px, md 28px, lg 30px. The default variant is intended for
 * compact toolbars and setting rows; heavy forms and modal footers use the
 * matching 28px Ant Design button baseline (32px for large controls).
 */
export const AppButton = React.forwardRef<HTMLButtonElement, AppButtonProps>(
  (
    {
      variant = 'default',
      size = 'md',
      icon,
      loading = false,
      block = false,
      children,
      className,
      disabled = false,
      type = 'button',
      ...rest
    },
    ref,
  ) => (
    <button
      ref={ref}
      {...rest}
      type={type}
      disabled={disabled || loading}
      aria-busy={loading || undefined}
      className={joinClassNames(
        styles.button,
        BUTTON_VARIANT_CLASS[variant],
        BUTTON_SIZE_CLASS[size],
        block && styles.block,
        loading && styles.loading,
        className,
      )}
    >
      {loading ? (
        <span className={styles.spinner} aria-hidden="true" />
      ) : icon ? (
        <span className={styles.icon} aria-hidden="true">
          {icon}
        </span>
      ) : null}
      {children}
    </button>
  ),
);

AppButton.displayName = 'AppButton';

/**
 * Compact icon-only action with a stable 26×26 / 28×28 hit area.
 * When `aria-label` is omitted it falls back to `title` so icon actions keep
 * an accessible name.
 */
export const AppIconButton = React.forwardRef<HTMLButtonElement, AppIconButtonProps>(
  (
    {
      icon,
      size = 'md',
      variant = 'ghost',
      danger = false,
      loading = false,
      className,
      disabled = false,
      type = 'button',
      ...rest
    },
    ref,
  ) => (
    <button
      ref={ref}
      {...rest}
      type={type}
      aria-label={rest['aria-label'] ?? rest.title}
      aria-busy={loading || undefined}
      disabled={disabled || loading}
      className={joinClassNames(
        styles.iconButton,
        size === 'sm' ? styles.iconSm : styles.iconMd,
        variant === 'default' && styles.iconDefault,
        danger && styles.iconDanger,
        loading && styles.loading,
        className,
      )}
    >
      {loading ? (
        <span className={styles.spinner} aria-hidden="true" />
      ) : (
        <span className={styles.icon} aria-hidden="true">
          {icon}
        </span>
      )}
    </button>
  ),
);

AppIconButton.displayName = 'AppIconButton';

export default AppButton;
