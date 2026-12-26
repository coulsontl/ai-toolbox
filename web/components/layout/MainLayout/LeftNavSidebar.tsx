import React from 'react';
import { Tooltip } from '@/ui';
import { useTranslation } from 'react-i18next';
import { ChevronsUp, PanelLeft, PanelRight } from 'lucide-react';
import AiMarkIcon from '@/assets/ai-mark.png';
import styles from './LeftNavSidebar.module.less';

export type LeftNavStatusColor = 'gray' | 'green' | 'orange' | 'red';

export interface LeftNavSidebarItem {
  key: string;
  label: string;
  icon: React.ReactNode;
  active?: boolean;
  /** Tooltip shown in the collapsed rail; falls back to `label`. */
  tooltip?: string;
  /** Sync status dot rendered at the end of the row (or as a badge when collapsed). */
  statusColor?: LeftNavStatusColor;
  /** Non-color status text exposed through the accessible name and Tooltip. */
  statusLabel?: string;
  onClick: () => void;
}

interface LeftNavSidebarProps {
  collapsed: boolean;
  onToggleCollapsed: () => void;
  /** Top inset reserved for the macOS overlay drag bar. */
  dragBarHeight: number;
  mainItems: LeftNavSidebarItem[];
  pinnedItems: LeftNavSidebarItem[];
  collapsedItems: LeftNavSidebarItem[];
  collapsedGroupExpanded: boolean;
  onToggleCollapsedGroup: () => void;
  settingsItem: LeftNavSidebarItem;
}

const joinClassNames = (...classNames: Array<string | false | null | undefined>) =>
  classNames.filter(Boolean).join(' ');

const STATUS_DOT_CLASS: Record<LeftNavStatusColor, string> = {
  gray: styles.statusDotGray,
  green: styles.statusDotGreen,
  orange: styles.statusDotOrange,
  red: styles.statusDotRed,
};

const LeftNavSidebar: React.FC<LeftNavSidebarProps> = ({
  collapsed,
  onToggleCollapsed,
  dragBarHeight,
  mainItems,
  pinnedItems,
  collapsedItems,
  collapsedGroupExpanded,
  onToggleCollapsedGroup,
  settingsItem,
}) => {
  const { t } = useTranslation();

  const renderItem = (item: LeftNavSidebarItem) => {
    const baseTooltip = item.tooltip ?? item.label;
    const statusTooltip =
      item.statusLabel && !baseTooltip.includes(item.statusLabel)
        ? `${baseTooltip} · ${item.statusLabel}`
        : baseTooltip;
    // Collapsed entries always have a tooltip; expanded entries only need one
    // when they carry a non-color status that the dot alone cannot convey.
    const tooltipTitle = collapsed || item.statusLabel ? statusTooltip : undefined;
    const ariaLabel = item.statusLabel
      ? `${item.label} (${item.statusLabel})`
      : item.label;
    return (
      <Tooltip key={item.key} title={tooltipTitle} placement="right">
        <button
          type="button"
          className={joinClassNames(styles.navItem, item.active && styles.navItemActive)}
          aria-label={ariaLabel}
          aria-current={item.active ? 'page' : undefined}
          onClick={item.onClick}
        >
          <span className={styles.navIcon} aria-hidden="true">
            {item.icon}
          </span>
          <span className={styles.navLabel}>{item.label}</span>
          {item.statusColor ? (
            <span
              className={joinClassNames(styles.statusDot, STATUS_DOT_CLASS[item.statusColor])}
              aria-hidden="true"
            />
          ) : null}
        </button>
      </Tooltip>
    );
  };

  const collapsedGroupToggleLabel = collapsedGroupExpanded
    ? t('settings.leftNav.collapseGroup', { count: collapsedItems.length })
    : t('settings.leftNav.expandGroup', { count: collapsedItems.length });

  return (
    <aside
      className={joinClassNames(styles.sidebar, collapsed && styles.sidebarCollapsed)}
      style={dragBarHeight > 0 ? { paddingTop: dragBarHeight } : undefined}
    >
      <div className={styles.header} data-tauri-drag-region>
        {collapsed ? (
          <Tooltip title={t('settings.nav.expand')} placement="right">
            <button
              type="button"
              className={styles.navCollapse}
              style={{ WebkitAppRegion: 'no-drag' } as React.CSSProperties}
              aria-label={t('settings.nav.expand')}
              aria-expanded={false}
              onClick={onToggleCollapsed}
            >
              <PanelRight size={16} strokeWidth={1.6} />
            </button>
          </Tooltip>
        ) : (
          <>
            <div className={styles.brandWordmark} data-tauri-drag-region>
              <img
                src={AiMarkIcon}
                alt=""
                className={styles.brandMark}
                aria-hidden="true"
                data-tauri-drag-region
              />
              <span data-tauri-drag-region>Toolbox</span>
            </div>
            <Tooltip title={t('settings.nav.collapse')} placement="right">
              <button
                type="button"
                className={styles.navCollapse}
                style={{ WebkitAppRegion: 'no-drag' } as React.CSSProperties}
                aria-label={t('settings.nav.collapse')}
                aria-expanded={true}
                onClick={onToggleCollapsed}
              >
                <PanelLeft size={16} strokeWidth={1.6} />
              </button>
            </Tooltip>
          </>
        )}
      </div>

      <nav className={styles.nav} aria-label={t('settings.leftNav.ariaLabel')}>
        {mainItems.map(renderItem)}
      </nav>

      <div className={styles.bottomArea}>
        <div className={styles.bottomList}>
          {collapsedItems.length > 0 ? (
            <>
              {/* Hidden content stays mounted for the collapse animation but is
                  inert so it cannot receive keyboard focus. It sits above the
                  toggle so entries expand upward from the arrow, mirroring the
                  top toolbar's « control. */}
              <div
                className={joinClassNames(
                  styles.collapsedGroup,
                  collapsedGroupExpanded && styles.collapsedGroupExpanded,
                )}
                aria-hidden={!collapsedGroupExpanded}
                inert={!collapsedGroupExpanded ? true : undefined}
              >
                <div className={styles.collapsedGroupInner}>
                  {collapsedItems.map(renderItem)}
                </div>
              </div>
              <Tooltip title={collapsedGroupToggleLabel} placement="right">
                <button
                  type="button"
                  className={joinClassNames(styles.navItem, styles.groupToggle)}
                  aria-expanded={collapsedGroupExpanded}
                  aria-label={collapsedGroupToggleLabel}
                  onClick={onToggleCollapsedGroup}
                >
                  <span className={styles.navIcon} aria-hidden="true">
                    <ChevronsUp
                      size={16}
                      className={joinClassNames(
                        styles.groupToggleIcon,
                        collapsedGroupExpanded && styles.groupToggleIconFlipped,
                      )}
                    />
                  </span>
                  <span className={styles.navLabel}>
                    {collapsedGroupExpanded
                      ? t('settings.leftNav.collapse')
                      : t('settings.leftNav.expand')}
                  </span>
                </button>
              </Tooltip>
            </>
          ) : null}

          {pinnedItems.map(renderItem)}
        </div>

        <div className={styles.settingsArea}>{renderItem(settingsItem)}</div>
      </div>
    </aside>
  );
};

export default LeftNavSidebar;
