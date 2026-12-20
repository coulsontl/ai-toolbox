import React from 'react';
import { Dropdown, Tooltip, type MenuProps } from 'antd';
import {
  ArrowDownAZ,
  ArrowUpAZ,
  ArrowUpDown,
  Check,
  ChevronDown,
  ChevronRight,
  Clock,
  GripVertical,
  KeyRound,
  Loader2,
  PackageCheck,
  PanelLeftClose,
  PanelLeftOpen,
  Plus,
  RefreshCw,
  Route,
  ScrollText,
  Store,
  Terminal,
  UserCog,
  Users,
  Wrench,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  DndContext,
  closestCenter,
  PointerSensor,
  useSensor,
  useSensors,
  type DragEndEvent,
} from '@dnd-kit/core';
import {
  SortableContext,
  useSortable,
  verticalListSortingStrategy,
} from '@dnd-kit/sortable';
import { restrictToVerticalAxis } from '@dnd-kit/modifiers';
import { CSS } from '@dnd-kit/utilities';
import type {
  BunRuntimeStatus,
  PluginListSortMode,
  PluginListSortState,
  RegisteredPluginPage,
} from '@/services';
import {
  normalizePluginListSortMode,
  normalizePluginOrderIds,
  reorderIdsByDrag,
  sortPluginPages,
} from '../utils/listSortHelpers';
import { getPluginPageTitle } from '../utils/pluginFormatters';
import { PLUGIN_TABS, type PluginsPageTab } from '../utils/pluginNavigation';
import PluginPageGlyph from './PluginPageGlyph';
import styles from './PluginSidebar.module.less';

const TAB_ICONS: Record<PluginsPageTab, React.ReactNode> = {
  installed: <PackageCheck size={15} aria-hidden="true" />,
  accounts: <Users size={15} aria-hidden="true" />,
  routes: <Route size={15} aria-hidden="true" />,
  tools: <Wrench size={15} aria-hidden="true" />,
  'api-keys': <KeyRound size={15} aria-hidden="true" />,
  personas: <UserCog size={15} aria-hidden="true" />,
  tasks: <Clock size={15} aria-hidden="true" />,
  market: <Store size={15} aria-hidden="true" />,
  runtime: <Terminal size={15} aria-hidden="true" />,
  logs: <ScrollText size={15} aria-hidden="true" />,
};

const MANAGE_GROUP_COLLAPSED_KEY = 'ai-toolbox:plugins-sidebar-manage-collapsed';

const getPluginPageKey = (page: Pick<RegisteredPluginPage, 'pluginId' | 'pageId'>) =>
  `${page.pluginId}:${page.pageId}`;

interface PluginSidebarProps {
  collapsed: boolean;
  overlay?: boolean;
  onToggleCollapsed: () => void;
  activeTab: PluginsPageTab | null;
  activePageKey: string | null;
  counts: Partial<Record<PluginsPageTab, number>>;
  pages: RegisteredPluginPage[];
  onSelectTab: (tab: PluginsPageTab) => void;
  onSelectPage: (page: RegisteredPluginPage) => void;
  onInstall: () => void;
  onRefresh: () => void;
  refreshing: boolean;
  bunStatus: BunRuntimeStatus | null;
  bunBusy: boolean;
  onBunClick: () => void;
  /** Persisted plugin-page sort mode; defaults to `'default'` when omitted. */
  pageSortMode?: PluginListSortMode;
  /** Persisted custom plugin-page order (`pluginId:pageId` keys). */
  pageOrder?: string[];
  onPageSortModeChange?: (nextMode: PluginListSortMode) => void | Promise<void>;
  onPageOrderChange?: (nextOrder: string[]) => void | Promise<void>;
}

interface SidebarPageItemProps {
  page: RegisteredPluginPage;
  title: string;
  selected: boolean;
  collapsed: boolean;
  onSelect: () => void;
}

const SidebarPageButton: React.FC<SidebarPageItemProps> = ({
  page,
  title,
  selected,
  collapsed,
  onSelect,
}) => (
  <Tooltip title={collapsed ? title : undefined} placement="right">
    <button
      type="button"
      className={`${styles.navItem} ${selected ? styles.navItemActive : ''}`}
      aria-label={title}
      aria-current={selected ? 'page' : undefined}
      onClick={onSelect}
    >
      <span className={styles.navIcon}>
        <PluginPageGlyph
          iconDataUrl={page.iconDataUrl}
          pluginIcon={page.pluginIcon}
          pluginName={page.pluginName || page.packageName}
          title={title}
          size={collapsed ? 22 : 24}
        />
      </span>
      {!collapsed ? <span className={styles.navLabel}>{title}</span> : null}
    </button>
  </Tooltip>
);

interface SortableSidebarPageItemProps extends SidebarPageItemProps {
  pageKey: string;
  draggable: boolean;
  dragLabel: string;
}

const SortableSidebarPageItem: React.FC<SortableSidebarPageItemProps> = ({
  page,
  pageKey,
  title,
  selected,
  collapsed,
  onSelect,
  draggable,
  dragLabel,
}) => {
  const {
    attributes,
    listeners,
    setNodeRef,
    transform,
    transition,
    isDragging,
  } = useSortable({
    id: pageKey,
    disabled: { draggable: !draggable, droppable: !draggable },
  });
  const itemClassName = [
    styles.navItem,
    selected ? styles.navItemActive : '',
    isDragging ? styles.navItemDragging : '',
  ].filter(Boolean).join(' ');

  return (
    <button
      ref={setNodeRef}
      type="button"
      className={itemClassName}
      style={{
        transform: CSS.Transform.toString(transform),
        transition,
      }}
      aria-label={title}
      aria-current={selected ? 'page' : undefined}
      {...attributes}
      {...listeners}
      onClick={onSelect}
    >
      <span className={styles.navIcon}>
        <PluginPageGlyph
          iconDataUrl={page.iconDataUrl}
          pluginIcon={page.pluginIcon}
          pluginName={page.pluginName || page.packageName}
          title={title}
          size={collapsed ? 22 : 24}
        />
      </span>
      {!collapsed ? (
        <>
          <span className={styles.navLabel}>{title}</span>
          <span className={styles.pageDragGrip} title={dragLabel} aria-hidden="true">
            <GripVertical size={12} />
          </span>
        </>
      ) : null}
    </button>
  );
};

const PluginSidebar: React.FC<PluginSidebarProps> = ({
  collapsed,
  overlay = false,
  onToggleCollapsed,
  activeTab,
  activePageKey,
  counts,
  pages,
  onSelectTab,
  onSelectPage,
  onInstall,
  onRefresh,
  refreshing,
  bunStatus,
  bunBusy,
  onBunClick,
  pageSortMode,
  pageOrder,
  onPageSortModeChange,
  onPageOrderChange,
}) => {
  const { t, i18n } = useTranslation();
  const [manageGroupCollapsed, setManageGroupCollapsed] = React.useState(
    () => window.localStorage.getItem(MANAGE_GROUP_COLLAPSED_KEY) === '1',
  );
  const [reorderingPages, setReorderingPages] = React.useState(false);
  const [pageReorderMode, setPageReorderMode] = React.useState(false);
  const [localPageSort, setLocalPageSort] = React.useState<PluginListSortState>({
    sortMode: 'default',
    order: [],
  });
  const showManageItems = !manageGroupCollapsed || collapsed;

  const resolvedPageSortMode = normalizePluginListSortMode(
    pageSortMode ?? localPageSort.sortMode,
  );
  const resolvedPageOrder = React.useMemo(
    () => normalizePluginOrderIds(pageOrder ?? localPageSort.order),
    [pageOrder, localPageSort.order],
  );
  const pageSensors = useSensors(
    useSensor(PointerSensor, { activationConstraint: { distance: 5 } }),
  );

  const sortedPages = React.useMemo(
    () => sortPluginPages(
      pages,
      resolvedPageSortMode,
      resolvedPageOrder,
      getPluginPageKey,
      (page) => getPluginPageTitle(page, i18n.language),
      i18n.language,
    ),
    [i18n.language, pages, resolvedPageOrder, resolvedPageSortMode],
  );

  const canSortPages = !collapsed && pages.length > 1;
  const sortablePages = canSortPages && pageReorderMode;
  const canDragPages = sortablePages && !reorderingPages;

  React.useEffect(() => {
    if (collapsed || pages.length <= 1) {
      setPageReorderMode(false);
    }
  }, [collapsed, pages.length]);

  const pageSortModeLabel = resolvedPageSortMode === 'name_asc'
    ? t('plugins.sidebar.sort.triggerNameAsc')
    : resolvedPageSortMode === 'name_desc'
      ? t('plugins.sidebar.sort.triggerNameDesc')
      : resolvedPageSortMode === 'custom'
        ? t('plugins.sidebar.sort.triggerCustom')
        : t('plugins.sidebar.sort.triggerDefault');

  const pageSortMenuItems: MenuProps['items'] = [
    {
      key: 'default',
      icon: resolvedPageSortMode === 'default'
        ? <Check size={13} className={styles.sortMenuCheck} aria-hidden="true" />
        : <span className={styles.sortMenuCheckSlot} aria-hidden="true" />,
      label: t('plugins.sidebar.sort.menuDefault'),
    },
    {
      key: 'name_asc',
      icon: resolvedPageSortMode === 'name_asc'
        ? <Check size={13} className={styles.sortMenuCheck} aria-hidden="true" />
        : <span className={styles.sortMenuCheckSlot} aria-hidden="true" />,
      label: t('plugins.sidebar.sort.menuNameAsc'),
    },
    {
      key: 'name_desc',
      icon: resolvedPageSortMode === 'name_desc'
        ? <Check size={13} className={styles.sortMenuCheck} aria-hidden="true" />
        : <span className={styles.sortMenuCheckSlot} aria-hidden="true" />,
      label: t('plugins.sidebar.sort.menuNameDesc'),
    },
    {
      key: 'custom',
      icon: resolvedPageSortMode === 'custom'
        ? <Check size={13} className={styles.sortMenuCheck} aria-hidden="true" />
        : <span className={styles.sortMenuCheckSlot} aria-hidden="true" />,
      label: t('plugins.sidebar.sort.menuCustom'),
    },
    { type: 'divider' },
    {
      key: 'start-reorder',
      icon: <GripVertical size={13} aria-hidden="true" />,
      label: t('plugins.sidebar.sort.startReorder'),
    },
  ];

  const handlePageSortModeSelect = (nextMode: PluginListSortMode) => {
    const targetMode = normalizePluginListSortMode(nextMode);
    if (targetMode === resolvedPageSortMode) {
      return;
    }
    if (onPageSortModeChange) {
      void Promise.resolve(onPageSortModeChange(targetMode)).catch(() => undefined);
      return;
    }
    setLocalPageSort((previous) => ({ ...previous, sortMode: targetMode }));
  };

  const handleStartPageReorder = () => {
    if (pages.length <= 1) {
      return;
    }
    setPageReorderMode(true);
    if (resolvedPageSortMode !== 'custom') {
      handlePageSortModeSelect('custom');
    }
  };

  const handlePageDragEnd = (event: DragEndEvent) => {
    if (reorderingPages) {
      return;
    }
    const { active, over } = event;
    if (!over || active.id === over.id) {
      return;
    }
    const activeKey = String(active.id);
    const overKey = String(over.id);
    const fullCustomPageKeys = sortPluginPages(
      pages,
      'custom',
      resolvedPageOrder,
      getPluginPageKey,
      (page) => getPluginPageTitle(page, i18n.language),
      i18n.language,
    ).map(getPluginPageKey);
    const nextOrder = reorderIdsByDrag(fullCustomPageKeys, activeKey, overKey);
    if (!nextOrder) {
      return;
    }
    setReorderingPages(true);
    const applyOrder = () => {
      if (onPageOrderChange) {
        return Promise.resolve(onPageOrderChange(nextOrder)).catch(() => undefined);
      }
      setLocalPageSort((previous) => ({ ...previous, order: nextOrder }));
      return Promise.resolve();
    };
    void applyOrder().finally(() => setReorderingPages(false));
  };

  React.useEffect(() => {
    window.localStorage.setItem(MANAGE_GROUP_COLLAPSED_KEY, manageGroupCollapsed ? '1' : '0');
  }, [manageGroupCollapsed]);

  const bunAvailable = Boolean(bunStatus?.available);
  const bunPreparing = Boolean(bunStatus?.downloading);

  const bunTooltip = bunAvailable
    ? t('plugins.page.bun.readyTooltip', {
      version: bunStatus?.version ?? bunStatus?.expectedVersion ?? '',
    })
    : bunPreparing
      ? t('plugins.page.bun.downloadingTooltip')
      : t('plugins.page.bun.missingTooltip');

  return (
    <aside
      className={[
        styles.sidebar,
        collapsed ? styles.sidebarCollapsed : '',
        overlay ? styles.sidebarOverlay : '',
      ].filter(Boolean).join(' ')}
    >
      <div className={styles.header}>
        {!collapsed ? (
          <span className={styles.brandTitle}>{t('plugins.page.title')}</span>
        ) : null}
        <Tooltip
          title={collapsed ? t('plugins.sidebar.expand') : t('plugins.sidebar.collapse')}
          placement="right"
        >
          <button
            type="button"
            className={styles.iconButton}
            aria-label={collapsed ? t('plugins.sidebar.expand') : t('plugins.sidebar.collapse')}
            onClick={onToggleCollapsed}
          >
            {collapsed ? <PanelLeftOpen size={16} /> : <PanelLeftClose size={16} />}
          </button>
        </Tooltip>
      </div>

      <Tooltip title={collapsed ? t('plugins.page.actions.install') : undefined} placement="right">
        <button
          type="button"
          className={`${styles.installButton} ${collapsed ? styles.installButtonCollapsed : ''}`}
          aria-label={t('plugins.page.actions.install')}
          onClick={onInstall}
        >
          <Plus size={15} aria-hidden="true" />
          {!collapsed ? <span>{t('plugins.page.actions.install')}</span> : null}
        </button>
      </Tooltip>

      <nav className={styles.nav} aria-label={t('plugins.page.title')}>
        <div className={styles.group}>
          {!collapsed ? (
            <div className={styles.groupHeader}>
              <div className={styles.groupLabel}>{t('plugins.sidebar.groups.manage')}</div>
              <Tooltip
                title={
                  manageGroupCollapsed
                    ? t('plugins.sidebar.expandGroup')
                    : t('plugins.sidebar.collapseGroup')
                }
                placement="right"
              >
                <button
                  type="button"
                  className={styles.groupToggle}
                  aria-expanded={!manageGroupCollapsed}
                  aria-label={
                    manageGroupCollapsed
                      ? t('plugins.sidebar.expandGroup')
                      : t('plugins.sidebar.collapseGroup')
                  }
                  onClick={() => setManageGroupCollapsed((previous) => !previous)}
                >
                  {manageGroupCollapsed ? (
                    <ChevronRight size={14} aria-hidden="true" />
                  ) : (
                    <ChevronDown size={14} aria-hidden="true" />
                  )}
                </button>
              </Tooltip>
            </div>
          ) : null}
          {showManageItems
            ? PLUGIN_TABS.map((tab) => {
              const label = t(tab.labelKey);
              const count = counts[tab.key];
              const hasCount = typeof count === 'number';
              const itemLabel = hasCount
                ? t('plugins.sidebar.itemTooltip', { label, count })
                : label;
              const selected = activeTab === tab.key;
              return (
                <Tooltip
                  key={tab.key}
                  title={collapsed ? itemLabel : undefined}
                  placement="right"
                >
                  <button
                    type="button"
                    className={`${styles.navItem} ${selected ? styles.navItemActive : ''}`}
                    aria-label={itemLabel}
                    aria-current={selected ? 'page' : undefined}
                    onClick={() => onSelectTab(tab.key)}
                  >
                    <span className={styles.navIcon}>{TAB_ICONS[tab.key]}</span>
                    {!collapsed ? (
                      <>
                        <span className={styles.navLabel}>{label}</span>
                        {hasCount ? <span className={styles.navCount}>{count}</span> : null}
                      </>
                    ) : null}
                  </button>
                </Tooltip>
              );
            })
            : null}
        </div>

        {pages.length > 0 ? (
          <div className={styles.group}>
            {!collapsed ? (
              pages.length > 1 ? (
                <div className={styles.groupHeader}>
                  <div className={styles.groupLabel}>
                    {t('plugins.sidebar.groups.pages')}
                  </div>
                  {pageReorderMode ? (
                    <button
                      type="button"
                      className={styles.groupDoneButton}
                      onClick={() => setPageReorderMode(false)}
                    >
                      <Check size={12} aria-hidden="true" />
                      <span>{t('plugins.sidebar.sort.done')}</span>
                    </button>
                  ) : (
                    <Dropdown
                      trigger={['click']}
                      placement="bottomRight"
                      menu={{
                        items: pageSortMenuItems,
                        onClick: ({ key }) => {
                          if (key === 'start-reorder') {
                            handleStartPageReorder();
                            return;
                          }
                          handlePageSortModeSelect(normalizePluginListSortMode(key));
                        },
                      }}
                    >
                      <span className={styles.groupToggleWrap}>
                        <Tooltip
                          title={t('plugins.sidebar.sort.tooltip', {
                            mode: pageSortModeLabel,
                          })}
                          placement="right"
                        >
                          <button
                            type="button"
                            className={`${styles.groupToggle} ${
                              resolvedPageSortMode !== 'default'
                                ? styles.groupToggleActive
                                : ''
                            }`}
                            aria-label={t('plugins.sidebar.sort.groupToggleAria')}
                            aria-haspopup="menu"
                          >
                            {resolvedPageSortMode === 'name_asc' ? (
                              <ArrowDownAZ size={13} aria-hidden="true" />
                            ) : resolvedPageSortMode === 'name_desc' ? (
                              <ArrowUpAZ size={13} aria-hidden="true" />
                            ) : (
                              <ArrowUpDown size={13} aria-hidden="true" />
                            )}
                          </button>
                        </Tooltip>
                      </span>
                    </Dropdown>
                  )}
                </div>
              ) : (
                <div className={styles.groupLabel}>{t('plugins.sidebar.groups.pages')}</div>
              )
            ) : (
              <div className={styles.groupDivider} aria-hidden="true" />
            )}
            {sortablePages ? (
              <DndContext
                sensors={pageSensors}
                collisionDetection={closestCenter}
                modifiers={[restrictToVerticalAxis]}
                onDragEnd={handlePageDragEnd}
              >
                <SortableContext
                  items={sortedPages.map(getPluginPageKey)}
                  strategy={verticalListSortingStrategy}
                >
                  {sortedPages.map((page) => {
                    const pageKey = getPluginPageKey(page);
                    const title = getPluginPageTitle(page, i18n.language);
                    return (
                      <SortableSidebarPageItem
                        key={pageKey}
                        page={page}
                        pageKey={pageKey}
                        title={title}
                        selected={activePageKey === pageKey}
                        collapsed={false}
                        onSelect={() => onSelectPage(page)}
                        draggable={canDragPages}
                        dragLabel={t('plugins.sidebar.sort.dragHandle')}
                      />
                    );
                  })}
                </SortableContext>
              </DndContext>
            ) : (
              sortedPages.map((page) => {
                const pageKey = getPluginPageKey(page);
                const title = getPluginPageTitle(page, i18n.language);
                return (
                  <SidebarPageButton
                    key={pageKey}
                    page={page}
                    title={title}
                    selected={activePageKey === pageKey}
                    collapsed={collapsed}
                    onSelect={() => onSelectPage(page)}
                  />
                );
              })
            )}
          </div>
        ) : null}
      </nav>

      <div className={styles.footer}>
        <Tooltip title={collapsed ? bunTooltip : undefined} placement="right">
          <button
            type="button"
            className={`${styles.bunButton} ${collapsed ? styles.bunButtonCollapsed : ''}`}
            aria-label={bunTooltip}
            onClick={onBunClick}
            disabled={bunBusy || bunPreparing || !bunStatus}
          >
            {bunBusy || bunPreparing ? (
              <Loader2 size={13} className={styles.spin} aria-hidden="true" />
            ) : (
              <span
                className={`${styles.bunDot} ${bunAvailable ? styles.bunDotReady : styles.bunDotMissing}`}
                aria-hidden="true"
              />
            )}
            {!collapsed ? (
              <span className={styles.bunText}>
                {bunBusy || bunPreparing
                  ? t('plugins.page.bun.downloading')
                  : bunAvailable
                    ? t('plugins.page.bun.ready', {
                      version: bunStatus?.version ?? bunStatus?.expectedVersion ?? '',
                    })
                    : bunStatus
                      ? t('plugins.page.bun.missing')
                      : t('plugins.page.bun.checking')}
              </span>
            ) : null}
          </button>
        </Tooltip>
        <Tooltip title={t('plugins.page.actions.refresh')} placement="right">
          <button
            type="button"
            className={styles.iconButton}
            aria-label={t('plugins.page.actions.refresh')}
            onClick={onRefresh}
            disabled={refreshing}
          >
            <RefreshCw
              size={15}
              className={refreshing ? styles.spin : undefined}
              aria-hidden="true"
            />
          </button>
        </Tooltip>
      </div>
    </aside>
  );
};

export default PluginSidebar;
