import React from 'react';
import { PanelLeftClose, PanelLeftOpen } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { Tooltip } from '@/ui';
import styles from './SidebarRail.module.less';

const joinClassNames = (...classNames: Array<string | false | null | undefined>) =>
  classNames.filter(Boolean).join(' ');

export interface SidebarRailProps {
  title?: React.ReactNode;
  collapsed?: boolean;
  collapsible?: boolean;
  onToggleCollapsed?: () => void;
  collapseLabel?: string;
  expandLabel?: string;
  topSlot?: React.ReactNode;
  footerSlot?: React.ReactNode;
  responsiveHorizontal?: boolean;
  className?: string;
  navClassName?: string;
  navRef?: React.Ref<HTMLElement>;
  navRole?: React.AriaRole;
  navAriaLabel?: string;
  navAriaOrientation?: 'horizontal' | 'vertical';
  onNavKeyDown?: React.KeyboardEventHandler<HTMLElement>;
  children: React.ReactNode;
}

export const SidebarRail: React.FC<SidebarRailProps> = ({
  title,
  collapsed = false,
  collapsible = false,
  onToggleCollapsed,
  collapseLabel,
  expandLabel,
  topSlot,
  footerSlot,
  responsiveHorizontal = false,
  className,
  navClassName,
  navRef,
  navRole,
  navAriaLabel,
  navAriaOrientation,
  onNavKeyDown,
  children,
}) => {
  const { t } = useTranslation();
  const resolvedCollapseLabel = collapseLabel ?? t('settings.nav.collapse');
  const resolvedExpandLabel = expandLabel ?? t('settings.nav.expand');
  const toggleLabel = collapsed ? resolvedExpandLabel : resolvedCollapseLabel;
  const showHeader = Boolean(title) || collapsible;

  return (
    <aside
      className={joinClassNames(
        styles.rail,
        collapsed && styles.railCollapsed,
        responsiveHorizontal && styles.responsiveHorizontal,
        className,
      )}
    >
      {showHeader ? (
        <div className={styles.header}>
          {!collapsed && title ? <span className={styles.title}>{title}</span> : null}
          {collapsible ? (
            <Tooltip title={toggleLabel} placement="right">
              <button
                type="button"
                className={styles.collapseButton}
                aria-label={toggleLabel}
                aria-expanded={!collapsed}
                onClick={onToggleCollapsed}
              >
                {collapsed ? <PanelLeftOpen size={16} /> : <PanelLeftClose size={16} />}
              </button>
            </Tooltip>
          ) : null}
        </div>
      ) : null}

      {topSlot}

      <nav
        ref={navRef}
        className={joinClassNames(styles.nav, navClassName)}
        role={navRole}
        aria-label={navAriaLabel}
        aria-orientation={navAriaOrientation}
        onKeyDown={onNavKeyDown}
      >
        {children}
      </nav>

      {footerSlot}
    </aside>
  );
};

export interface SidebarRailItemProps
  extends Omit<React.ButtonHTMLAttributes<HTMLButtonElement>, 'children'> {
  icon?: React.ReactNode;
  iconClassName?: string;
  label: React.ReactNode;
  tooltip?: React.ReactNode;
  active?: boolean;
  collapsed?: boolean;
  trailing?: React.ReactNode;
}

export const SidebarRailItem = React.forwardRef<HTMLButtonElement, SidebarRailItemProps>(
  (
    {
      icon,
      iconClassName,
      label,
      tooltip,
      'aria-label': ariaLabel,
      active = false,
      collapsed = false,
      trailing,
      className,
      type = 'button',
      ...rest
    },
    ref,
  ) => {
    // Collapsed rails are icon-only, so the label (or an explicit tooltip)
    // carries the accessible cue; expanded rows never wrap in an extra Tooltip.
    const resolvedTooltip = collapsed
      ? (tooltip ?? (typeof label === 'string' ? label : undefined))
      : undefined;
    const resolvedAriaLabel = ariaLabel ?? (collapsed && typeof label === 'string' ? label : undefined);
    const button = (
      <button
        ref={ref}
        type={type}
        className={joinClassNames(
          styles.item,
          active && styles.itemActive,
          collapsed && styles.itemCollapsed,
          className,
        )}
        aria-label={resolvedAriaLabel}
        {...rest}
      >
        {icon ? (
          <span className={joinClassNames(styles.icon, iconClassName)} aria-hidden="true">
            {icon}
          </span>
        ) : null}
        <span className={styles.label}>{label}</span>
        {!collapsed && trailing ? trailing : null}
      </button>
    );

    if (resolvedTooltip === undefined || resolvedTooltip === null || resolvedTooltip === '') {
      return button;
    }

    return (
      <Tooltip title={resolvedTooltip} placement="right">
        {button}
      </Tooltip>
    );
  },
);

SidebarRailItem.displayName = 'SidebarRailItem';

export default SidebarRail;
