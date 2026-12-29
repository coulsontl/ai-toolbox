import React from 'react';
import { Tabs, Tooltip } from '@/ui';
import { useNavigate, useLocation } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import { listen } from '@tauri-apps/api/event';
import { RobotOutlined, SettingOutlined } from '@ant-design/icons';
import { BarChart3, Blocks, ChevronsLeft, Clock, FileText, Globe, Image, Network, Route, Server, Sparkles, Terminal, UserCog, Users } from 'lucide-react';
import { platform } from '@tauri-apps/plugin-os';
import { takePendingTrayNavigation } from '@/services';
import {
  GATEWAY_SHORTCUT_SUB_TABS,
  MODULES,
  PLUGIN_SHORTCUT_SUB_TABS,
  type SubTab,
} from '@/constants';
import { usePluginAgentTabs } from '@/features/coding/shared/plugins/usePluginAgentTabs';
import { usePluginPages } from '@/features/coding/shared/plugins/usePluginPages';
import { isPluginPageTabKey, resolveOrderedCodingSubTabs } from '@/utils/codingTabOrder';
import { partitionRightToolbarItems, resolveRightToolbarOrder } from '@/utils/toolbarCollapse';
import { resolveMacDragBarHeight } from '@/utils/uiZoom';
import { useAppStore, useSettingsStore, useRuntimeStore } from '@/stores';
import { useThemeStore } from '@/stores/themeStore';
import { WSLStatusIndicator } from '@/features/settings/components/WSLStatusIndicator';
import { WSLSyncModal } from '@/features/settings/components/WSLSyncModal';
import { useWSLSync } from '@/features/settings/hooks/useWSLSync';
import { SSHStatusIndicator } from '@/features/settings/components/SSHStatusIndicator';
import { SSHSyncModal } from '@/features/settings/components/SSHSyncModal';
import { useSSHSync } from '@/features/settings/hooks/useSSHSync';
import { SkillsButton } from '@/features/coding/skills';
import { McpButton } from '@/features/coding/mcp';
import { ImageButton } from '@/features/coding/image';
import { GatewayButton } from '@/features/coding/gateway';
import { PluginsButton } from '@/features/coding/plugins';
import {
  getLastPluginsPath,
  isPluginsPathPinnedToTopTab,
  isStandalonePluginsTabPath,
  resolvePluginTopTabKeyForPath,
} from '@/features/coding/plugins/utils/pluginNavigation';
import {
  getLastGatewayPath,
  isGatewayPathPinnedToTopTab,
  isStandaloneGatewayTabPath,
} from '@/features/coding/gateway/utils/gatewayNavigation';
import { ensureExtensionTrayClickListener } from '@/features/coding/plugins/utils/extensionTrayEvents';
import { ensureExtensionTaskTriggerListener } from '@/features/coding/plugins/utils/extensionTaskEvents';
import { usePluginCustomTabs } from '@/features/coding/shared/plugins/usePluginCustomTabs';
import { ToolIcon } from '@/features/coding/shared/toolIcon/ToolIcon';
import { MiniBrowserButton } from '@/features/mini-browser';
import KeepAliveOutlet from '@/components/layout/KeepAliveOutlet';
import { PAGE_ROUTES } from '@/app/routeConfig';
import { getRouteChrome, matchRouteEntry, resolveEmptyCodingTabsFallbackPath, resolveInitialTabPath, shouldShowRouteAppHeader } from '@/app/routeMatching';
import { isWebRuntime } from '@/platform/runtimeCapabilities';
import LeftNavSidebar, { type LeftNavSidebarItem } from './LeftNavSidebar';
import styles from './styles.module.less';

import OpencodeIcon from '@/assets/opencode.svg';
import ClaudeIcon from '@/assets/claude.svg';
import ChatgptIcon from '@/assets/chatgpt.svg';
import PiIcon from '@/assets/pi.svg';
import OmpIcon from '@/assets/omp.svg';
import OmoNativeIcon from '@/assets/omo-native.svg';
import WorkbuddyIcon from '@/assets/agent-icons/workbuddy.png';
import { Gemini, Grok, HermesAgent, Kimi, MCP, OpenClaw as OpenClawIcon, DeepSeek, Zhipu } from '@lobehub/icons';

const TAB_ICONS: Record<string, string> = {
  opencode: OpencodeIcon,
  claudecode: ClaudeIcon,
  claudedesktop: ClaudeIcon,
  codex: ChatgptIcon,
  pi: PiIcon,
  oh_my_pi: OmpIcon,
  omo_native: OmoNativeIcon,
  // WorkBuddy desktop and CodeBuddy Code are two front ends of one product, so
  // both tabs use the product mark.
  workbuddy: WorkbuddyIcon,
  codebuddy: WorkbuddyIcon,
};

// macOS Overlay 模式需要为交通灯按钮预留空间，Windows/Linux 使用原生标题栏
// Docker/Web builds run inside a normal browser (even on macOS), so no drag
// bar should reserve space there.
const DRAG_BAR_HEIGHT = isWebRuntime()
  ? 0
  : platform() === 'windows' || platform() === 'linux'
    ? 0
    : 28; // px
const HEADER_HEIGHT = 56; // px

// A pending tray route is a one-shot handoff. React StrictMode mounts effects
// twice in development, so cache the in-flight read: the second mount must see
// the same route instead of finding it already consumed by the first.
let pendingTrayNavigationPromise: Promise<string | null> | null = null;

const readPendingTrayNavigation = (): Promise<string | null> => {
  pendingTrayNavigationPromise ??= takePendingTrayNavigation();
  return pendingTrayNavigationPromise;
};

const MainLayout: React.FC = () => {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const location = useLocation();
  const { setCurrentModule, setCurrentSubTab, currentSubTab } = useAppStore();
  const { visibleTabs, collapsedToolbarTabs, rightToolbarOrder } = useSettingsStore();
  const { navLayout, leftNavCollapsed, setLeftNavCollapsed } = useSettingsStore();
  const { uiZoom } = useSettingsStore();
  const { capabilities } = useRuntimeStore();
  const { resolvedTheme } = useThemeStore();
  const { config, status, loadError } = useWSLSync();
  const { config: sshConfig, status: sshStatus } = useSSHSync();
  const mainRef = React.useRef<HTMLElement | null>(null);

  // Check if current platform is Windows (only show WSL on Windows)
  const isWindows = React.useMemo(() => platform() === 'windows', []);

  // WSL modal state
  const [wslModalOpen, setWslModalOpen] = React.useState(false);
  // SSH modal state
  const [sshModalOpen, setSSHModalOpen] = React.useState(false);
  // The collapsed toolbar group starts closed on every mount/open; the expanded
  // state is a transient interaction and is deliberately not persisted.
  const [collapsedToolbarExpanded, setCollapsedToolbarExpanded] = React.useState(false);

  // Tray clicks and scheduled-task triggers for extension plugins are emitted
  // while this window may still be navigating to /workbench. Keep one
  // window-wide listener mounted so events are queued instead of lost before
  // the frame handshakes and subscribes.
  React.useEffect(() => {
    if (!capabilities.supportsTray) return;
    void ensureExtensionTrayClickListener().catch(() => undefined);
    void ensureExtensionTaskTriggerListener().catch(() => undefined);
  }, [capabilities.supportsTray]);

  // Listen for WSL settings open event
  React.useEffect(() => {
    const handleOpenWSLSettings = () => setWslModalOpen(true);
    const handleOpenSSHSettings = () => setSSHModalOpen(true);
    window.addEventListener('open-wsl-settings', handleOpenWSLSettings);
    window.addEventListener('open-ssh-settings', handleOpenSSHSettings);
    return () => {
      window.removeEventListener('open-wsl-settings', handleOpenWSLSettings);
      window.removeEventListener('open-ssh-settings', handleOpenSSHSettings);
    };
  }, []);

  // Tray navigation entries (the usage line and the plugins shortcut): opening
  // the window counts as "show me that page", so the click navigates to the
  // target route. Tray clicks fire inside the native menu's modal loop, which
  // can run before this window's listener exists, so the backend also leaves a
  // pending route for the rebuilt webview to drain.
  //
  // The pending drain must win over the cold-boot "restore last tab" redirect
  // below: in lightweight mode both run in the same mount pass, and whichever
  // navigates last decides the route. `trayNavigationPendingRef` blocks that
  // redirect for the rest of this mount until the tray target has landed.
  const trayNavigationPendingRef = React.useRef(false);
  React.useEffect(() => {
    if (!capabilities.supportsTray) return;
    let disposed = false;
    const openTrayRoute = (route: string) => {
      trayNavigationPendingRef.current = true;
      navigate(route);
    };

    void (async () => {
      const pendingRoute = await readPendingTrayNavigation();
      if (!disposed && pendingRoute) {
        openTrayRoute(pendingRoute);
        // Consumed; a later remount must not replay the same route.
        pendingTrayNavigationPromise = null;
      }
    })();

    let unlisten: (() => void) | undefined;
    void listen<string>('tray-navigate', (event) => openTrayRoute(event.payload)).then(
      (dispose) => {
        if (disposed) {
          dispose();
          return;
        }
        unlisten = dispose;
      },
    );

    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [navigate, capabilities.supportsTray]);

  const isSettingsPage = location.pathname.startsWith('/settings');
  const isSkillsPage = location.pathname.startsWith('/skills');
  const isMcpPage = location.pathname.startsWith('/mcp');
  const isGatewayPage = location.pathname.startsWith('/gateway');
  const isPluginsPage = location.pathname.startsWith('/plugins');
  const isImagePage = location.pathname.startsWith('/images');
  // Plugin custom tabs fill the normal coding chrome: the top bar stays visible
  // and highlights the routed tab. They only look like standalone pages.
  const isWorkbenchPage = location.pathname.startsWith('/workbench');
  // The embedded browser workbench is a standalone page of its own now; it is
  // reached from the toolbar entry and keeps its own route.
  const isMiniBrowserPage = location.pathname.startsWith('/mini-browser');
  const currentRoute = React.useMemo(
    () => matchRouteEntry(PAGE_ROUTES, location.pathname),
    [location.pathname],
  );
  const routeChrome = React.useMemo(() => getRouteChrome(currentRoute), [currentRoute]);
  const showAppHeader = shouldShowRouteAppHeader(routeChrome);
  // Left navigation mode replaces the fixed top bar with the sidebar; secondary
  // routes without an app header keep neither chrome.
  const useLeftNav = navLayout === 'left' && showAppHeader;
  // Keep the macOS overlay drag bar aligned with the native traffic lights at any zoom.
  const effectiveDragBarHeight = DRAG_BAR_HEIGHT > 0
    ? resolveMacDragBarHeight(uiZoom, DRAG_BAR_HEIGHT)
    : 0;
  const headerTotalHeight = effectiveDragBarHeight + HEADER_HEIGHT;
  const contentTopOffset = useLeftNav
    ? effectiveDragBarHeight
    : showAppHeader
      ? headerTotalHeight
      : effectiveDragBarHeight;
  const isGatewayVisible = visibleTabs.includes('gateway');
  const isPluginsVisible = visibleTabs.includes('plugins');
  const isImageVisible = visibleTabs.includes('image');
  const isSkillsVisible = visibleTabs.includes('skills');
  const isMcpVisible = visibleTabs.includes('mcp');
  // The browser toolbar entry stays gated by `visibleTabs`. It is off by
  // default: the tab is opt-in.
  const isMiniBrowserVisible = capabilities.supportsMiniBrowser && visibleTabs.includes('miniBrowser');
  const isStandalonePage =
    isSettingsPage
    || isSkillsPage
    || isMcpPage
    || isGatewayPage
    || isPluginsPage
    || isImagePage
    || isMiniBrowserPage;
  const showCodingTabs = showAppHeader && routeChrome.mode === 'default';

  // Plugin CLI agents are runtime tabs: installing/enabling an agent adds its
  // entry without a static MODULES change. They follow the agent's own enabled
  // switch rather than `visibleTabs`, which the plugin center owns.
  const pluginAgentTabs = usePluginAgentTabs();
  const agentTabs = React.useMemo<SubTab[]>(
    () =>
      pluginAgentTabs.map((pluginTab) => ({
        key: pluginTab.key,
        // The resolved label is always present; this fallback keeps the
        // static-key scanner from seeing an empty translation key.
        labelKey: 'agentCli.sourcePlugin',
        label: pluginTab.label,
        icon: pluginTab.iconKey ? (
          <ToolIcon toolKey={pluginTab.iconKey} label={pluginTab.label} size={16} />
        ) : undefined,
        path: pluginTab.path,
      })),
    [pluginAgentTabs],
  );

  // Custom workbench tabs (`tab:*`) are runtime declarations too: installing
  // or enabling a plugin tab adds its entry without a static MODULES change.
  const { subTabs: pluginCustomTabs, ready: pluginCustomTabsReady } =
    usePluginCustomTabs();
  // Plugin pages (`page:*`) only enter the top bar when their own switch added
  // the key to `visibleTabs`; enabled-but-unpinned pages stay sidebar-only.
  const {
    pages: pluginPages,
    subTabs: pluginPageSubTabs,
    ready: pluginPagesReady,
  } = usePluginPages();
  const pinnedPluginPageTabs = React.useMemo(
    () => pluginPageSubTabs.filter((tab) => visibleTabs.includes(tab.key)),
    [pluginPageSubTabs, visibleTabs],
  );
  // Get coding module's subTabs, gated by visibility settings. Built-in plugin
  // shortcuts (`pluginAccounts` / `pluginRoutes` / `pluginPersonas` / `pluginTasks`) and gateway
  // shortcuts (`gatewayStatistics` / `gatewayRequests`) join the static
  // left-side tabs, while plugin CLI agent tabs (`agent:*`), custom workbench
  // tabs (`tab:*`) and pinned plugin pages (`page:*`) are positioned by
  // `visibleTabs` when it has a slot for them and appended at the end otherwise.
  const codingModule = MODULES.find((m) => m.key === 'coding');
  const pluginDynamicTabs = React.useMemo(
    () => [...agentTabs, ...pluginCustomTabs, ...pinnedPluginPageTabs],
    [agentTabs, pluginCustomTabs, pinnedPluginPageTabs],
  );
  const subTabs = React.useMemo(
    () => resolveOrderedCodingSubTabs(
      [
        ...(codingModule?.subTabs || []),
        ...PLUGIN_SHORTCUT_SUB_TABS,
        ...GATEWAY_SHORTCUT_SUB_TABS,
      ],
      pluginDynamicTabs,
      visibleTabs,
    ),
    [codingModule?.subTabs, pluginDynamicTabs, visibleTabs],
  );

  const matchedSubTab = React.useMemo<SubTab | null>(() => {
    const pathname = location.pathname;
    const direct = subTabs.find(
      (tab) => pathname === tab.path || pathname.startsWith(`${tab.path}/`),
    );
    if (direct) {
      return direct;
    }
    // A standalone plugin page URL may omit `pageId`
    // (`/plugins/tab/page/:pluginId`), which does not literally match the
    // pinned tab path; resolve the page first. Plugin-center management paths
    // resolve to null here and are owned by the toolbar Plugins button.
    if (isPluginsPage) {
      const topTabKey = resolvePluginTopTabKeyForPath(pathname, pluginPages);
      if (topTabKey) {
        return subTabs.find((tab) => tab.key === topTabKey) ?? null;
      }
    }
    return null;
  }, [isPluginsPage, location.pathname, pluginPages, subTabs]);
  // A `/plugins/*` or `/gateway/*` route backed by an enabled top tab behaves
  // like a normal tab page: the coding tab strip highlights it and the
  // corresponding toolbar button does not claim the active state.
  const isPluginsPathInTopTabs = isPluginsPage && matchedSubTab !== null;
  const isGatewayPathInTopTabs = isGatewayPage && matchedSubTab !== null;
  const isNonTabPage =
    !isPluginsPathInTopTabs && !isGatewayPathInTopTabs
    && (isStandalonePage || routeChrome.mode !== 'default');

  // Current active tab key
  const currentTabKey = React.useMemo(() => {
    if (matchedSubTab) {
      return matchedSubTab.key;
    }
    // An unknown or disabled workbench tab shows its own empty state; do not
    // claim that the first coding tab is active.
    if (isWorkbenchPage) {
      return '';
    }
    return subTabs[0]?.key || '';
  }, [isWorkbenchPage, matchedSubTab, subTabs]);

  // When every coding sub-tab is hidden (the Docker default view), `/` and
  // hidden coding routes have no tab to fall back to. Land on the first
  // visible core standalone module instead of rendering a blank workspace.
  const emptyCodingTabsRedirectRef = React.useRef<string | null>(null);
  React.useEffect(() => {
    if (subTabs.length > 0) {
      emptyCodingTabsRedirectRef.current = null;
      return;
    }
    if (isStandalonePage || isWorkbenchPage) {
      emptyCodingTabsRedirectRef.current = null;
      return;
    }
    // A tray click still resolving owns the route, same as the redirect below.
    if (trayNavigationPendingRef.current) {
      return;
    }
    // The persisted tab may be a plugin custom tab that adds a sub-tab once
    // its lookup settles; wait instead of jumping to the fallback route.
    if (currentSubTab?.startsWith('tab:') && !pluginCustomTabsReady) {
      return;
    }
    if (currentSubTab?.startsWith('page:') && !pluginPagesReady) {
      return;
    }
    const fallbackPath = resolveEmptyCodingTabsFallbackPath(visibleTabs);
    if (location.pathname === fallbackPath) {
      return;
    }
    // Prevent a repeated redirect from the same source route if the target
    // bounces back before this effect's state settles.
    if (emptyCodingTabsRedirectRef.current === location.pathname) {
      return;
    }
    emptyCodingTabsRedirectRef.current = location.pathname;
    navigate(fallbackPath, { replace: true });
  }, [
    currentSubTab,
    isStandalonePage,
    isWorkbenchPage,
    location.pathname,
    navigate,
    pluginCustomTabsReady,
    pluginPagesReady,
    subTabs.length,
    visibleTabs,
  ]);

  // Redirect to first visible tab when current path is a hidden coding tab
  React.useEffect(() => {
    if (subTabs.length === 0) {
      return;
    }

    if (routeChrome.mode === 'secondary') {
      if (routeChrome.ownerTabKey && !visibleTabs.includes(routeChrome.ownerTabKey)) {
        navigate(routeChrome.parentPath || subTabs[0].path, { replace: true });
      }
      return;
    }

    if (isStandalonePage) return;
    // The workbench renders its own empty state for an unknown or disabled
    // tab; redirecting here would flash the empty state away before the reader
    // can act on it.
    if (isWorkbenchPage) return;
    const isOnVisibleTab = subTabs.some(
      (tab) => location.pathname === tab.path || location.pathname.startsWith(`${tab.path}/`),
    );
    if (!isOnVisibleTab) {
      // A tray click that is still resolving owns the route; restoring the
      // last tab here would immediately navigate away from it.
      if (trayNavigationPendingRef.current) return;
      // The persisted tab may be a plugin custom tab whose lookup has not
      // settled yet; wait for it instead of falling back to the first tab.
      if (currentSubTab?.startsWith('tab:') && !pluginCustomTabsReady) return;
      if (currentSubTab?.startsWith('page:') && !pluginPagesReady) return;
      // Cold boot (window rebuild or app restart): prefer the last active
      // coding tab persisted by appStore over the first visible tab.
      const restoredPath = resolveInitialTabPath(location.pathname, PAGE_ROUTES, subTabs, currentSubTab);
      navigate(restoredPath ?? subTabs[0].path, { replace: true });
    }
  }, [
    currentSubTab,
    isStandalonePage,
    isWorkbenchPage,
    location.pathname,
    navigate,
    pluginCustomTabsReady,
    pluginPagesReady,
    routeChrome,
    subTabs,
    visibleTabs,
  ]);

  React.useEffect(() => {
    if (!isImagePage || isImageVisible) {
      return;
    }

    navigate(subTabs[0]?.path ?? '/settings', { replace: true });
  }, [isImagePage, isImageVisible, navigate, subTabs]);

  React.useEffect(() => {
    if (!isGatewayPage) {
      return;
    }
    if (isStandaloneGatewayTabPath(location.pathname)) {
      // Opt-in top-bar gateway tabs stay reachable even when the right-side
      // Gateway entry is hidden.
      if (isGatewayPathPinnedToTopTab(location.pathname, visibleTabs)) {
        return;
      }
      navigate(subTabs[0]?.path ?? '/settings', { replace: true });
      return;
    }
    // Gateway management paths stay gated by the right-side entry.
    if (!isGatewayVisible) {
      navigate(subTabs[0]?.path ?? '/settings', { replace: true });
    }
  }, [isGatewayPage, isGatewayVisible, location.pathname, navigate, subTabs, visibleTabs]);

  React.useEffect(() => {
    if (!isPluginsPage) {
      return;
    }
    if (isStandalonePluginsTabPath(location.pathname)) {
      // Opt-in top-bar plugin tabs stay reachable even when the right-side
      // Plugins entry is hidden.
      if (isPluginsPathPinnedToTopTab(location.pathname, visibleTabs, pluginPages)) {
        return;
      }
      // A cold-start standalone plugin page cannot be checked against the page
      // registry yet; wait for it instead of evicting a pinned page.
      if (
        location.pathname.startsWith('/plugins/tab/page/')
        && !pluginPagesReady
        && visibleTabs.some(isPluginPageTabKey)
      ) {
        return;
      }
      navigate(subTabs[0]?.path ?? '/settings', { replace: true });
      return;
    }
    // Plugin-center management paths stay gated by the right-side entry.
    if (!isPluginsVisible) {
      navigate(subTabs[0]?.path ?? '/settings', { replace: true });
    }
  }, [
    isPluginsPage,
    isPluginsVisible,
    location.pathname,
    navigate,
    pluginPages,
    pluginPagesReady,
    subTabs,
    visibleTabs,
  ]);

  // Hiding the toolbar entry must also evict its route: an open /mini-browser
  // page would otherwise stay reachable with no visible way back to it.
  React.useEffect(() => {
    if (!isMiniBrowserPage || isMiniBrowserVisible) {
      return;
    }

    navigate(subTabs[0]?.path ?? '/settings', { replace: true });
  }, [isMiniBrowserPage, isMiniBrowserVisible, navigate, subTabs]);

  React.useEffect(() => {
    if (!isSkillsPage || isSkillsVisible) {
      return;
    }

    navigate(subTabs[0]?.path ?? '/settings', { replace: true });
  }, [isSkillsPage, isSkillsVisible, navigate, subTabs]);

  React.useEffect(() => {
    if (!isMcpPage || isMcpVisible) {
      return;
    }

    navigate(subTabs[0]?.path ?? '/settings', { replace: true });
  }, [isMcpPage, isMcpVisible, navigate, subTabs]);

  // Right-side entries follow the user's saved drag order, falling back to the
  // platform default. Only entries that actually render take part in the
  // collapse split, so a collapsed key for a hidden entry never reserves space
  // or creates a toggle button.
  const rightToolbarNodeByKey = new Map<string, React.ReactNode>();
  if (visibleTabs.includes('ssh') && sshConfig && sshStatus) {
    rightToolbarNodeByKey.set(
      'ssh',
      <SSHStatusIndicator
        enabled={sshConfig.enabled}
        status={
          sshStatus.lastSyncStatus === 'success'
            ? 'success'
            : sshStatus.lastSyncStatus === 'error'
              ? 'error'
              : 'idle'
        }
        onClick={() => window.dispatchEvent(new CustomEvent('open-ssh-settings'))}
      />,
    );
  }
  if (visibleTabs.includes('wsl') && isWindows && capabilities.supportsWsl) {
    rightToolbarNodeByKey.set(
      'wsl',
      <WSLStatusIndicator
        enabled={config?.enabled ?? false}
        status={
          loadError || status?.lastSyncStatus === 'error'
            ? 'error'
            : status?.lastSyncStatus === 'success'
              ? 'success'
              : 'idle'
        }
        wslAvailable={status?.wslAvailable ?? false}
        onClick={() => window.dispatchEvent(new CustomEvent('open-wsl-settings'))}
      />,
    );
  }
  if (isSkillsVisible) {
    rightToolbarNodeByKey.set('skills', <SkillsButton />);
  }
  if (isMcpVisible) {
    rightToolbarNodeByKey.set('mcp', <McpButton />);
  }
  if (isMiniBrowserVisible) {
    rightToolbarNodeByKey.set('miniBrowser', <MiniBrowserButton />);
  }
  if (isGatewayVisible) {
    rightToolbarNodeByKey.set(
      'gateway',
      <GatewayButton
        hasActiveTopTab={isGatewayPathInTopTabs}
        targetPath={getLastGatewayPath()}
      />,
    );
  }
  if (isPluginsVisible) {
    rightToolbarNodeByKey.set(
      'plugins',
      <PluginsButton
        hasActiveTopTab={isPluginsPathInTopTabs}
        targetPath={getLastPluginsPath()}
      />,
    );
  }
  if (isImageVisible) {
    rightToolbarNodeByKey.set('image', <ImageButton />);
  }

  const rightToolbarItems: Array<{ key: string; node: React.ReactNode }> = [];
  for (const key of resolveRightToolbarOrder(isWindows, rightToolbarOrder)) {
    const node = rightToolbarNodeByKey.get(key);
    if (node) {
      rightToolbarItems.push({ key, node });
    }
  }

  const { collapsed: collapsedToolbarItems, pinned: pinnedToolbarItems } =
    partitionRightToolbarItems(rightToolbarItems, collapsedToolbarTabs);

  // Opening the app always starts collapsed. When the last collapsed entry is
  // removed (hidden or un-collapsed in Settings), drop back to the closed state.
  React.useEffect(() => {
    if (collapsedToolbarItems.length === 0) {
      setCollapsedToolbarExpanded(false);
    }
  }, [collapsedToolbarItems.length]);

  const collapsedToolbarToggleLabel = collapsedToolbarExpanded
    ? t('settings.tabVisibility.collapseExpandedToolbar')
    : t('settings.tabVisibility.expandCollapsedToolbar', {
        count: collapsedToolbarItems.length,
      });

  const handleTabChange = (key: string) => {
    const tab = subTabs.find((t) => t.key === key);
    if (tab) {
      setCurrentModule('coding');
      setCurrentSubTab(key);
      navigate(tab.path);
    }
  };

  const handleTabClick = (key: string) => {
    const tab = subTabs.find((t) => t.key === key);
    if (tab) {
      setCurrentModule('coding');
      setCurrentSubTab(key);
      navigate(tab.path);
    }
  };

  // Shared tab icon renderer: the top Tabs strip and the left navigation
  // sidebar must render the exact same icons for every coding/plugin/gateway tab.
  const renderSubTabIcon = (tab: SubTab): React.ReactNode => {
    if (tab.key === 'openclaw') {
      return resolvedTheme === 'dark' ? (
        <OpenClawIcon size={16} className={styles.tabIconColor} />
      ) : (
        <OpenClawIcon.Color size={16} className={styles.tabIconColor} />
      );
    }
    if (tab.key === 'grok') {
      return <Grok size={16} className={styles.tabIconColor} />;
    }
    if (tab.key === 'kimi') {
      return <Kimi size={16} className={styles.tabIconColor} />;
    }
    if (tab.key === 'geminicli') {
      return <Gemini.Color size={16} className={styles.tabIconColor} />;
    }
    if (tab.key === 'hermes') {
      return <HermesAgent size={16} className={styles.tabIconFixed} />;
    }
    if (tab.key === 'dsh') {
      return <DeepSeek.Color size={16} className={styles.tabIconColor} />;
    }
    if (tab.key === 'zcode') {
      return <Zhipu.Color size={16} className={styles.tabIconColor} />;
    }
    if (tab.key === 'pluginAccounts') {
      return <Users size={16} className={styles.tabIconColor} />;
    }
    if (tab.key === 'pluginRoutes') {
      return <Route size={16} className={styles.tabIconColor} />;
    }
    if (tab.key === 'pluginPersonas') {
      return <UserCog size={16} className={styles.tabIconColor} />;
    }
    if (tab.key === 'pluginTasks') {
      return <Clock size={16} className={styles.tabIconColor} />;
    }
    if (tab.key === 'gatewayStatistics') {
      return <BarChart3 size={16} className={styles.tabIconColor} />;
    }
    if (tab.key === 'gatewayRequests') {
      return <FileText size={16} className={styles.tabIconColor} />;
    }
    if (tab.key.startsWith('page:')) {
      return tab.icon ?? null;
    }
    if (tab.key.startsWith('agent:')) {
      return tab.icon ?? <RobotOutlined className={styles.tabIconColor} />;
    }
    if (tab.key.startsWith('tab:')) {
      return tab.icon ?? null;
    }
    if (TAB_ICONS[tab.key]) {
      return <img src={TAB_ICONS[tab.key]} className={styles.tabIcon} alt="" />;
    }
    return null;
  };

  const handleToggleLeftNavCollapsed = () => {
    void setLeftNavCollapsed(!leftNavCollapsed).catch((error) => {
      console.error('Failed to toggle left navigation sidebar:', error);
    });
  };

  // Left sidebar main entries follow the exact visible tab order at full width.
  const leftNavMainItems: LeftNavSidebarItem[] = showCodingTabs
    ? subTabs.map((tab) => ({
        key: tab.key,
        label: tab.label ?? t(tab.labelKey),
        icon: renderSubTabIcon(tab),
        active: !isNonTabPage && tab.key === currentTabKey,
        onClick: () => handleTabClick(tab.key),
      }))
    : [];

  // Status dots are color-only; mirror each color with a localized status
  // label so screen readers and tooltips can convey SSH/WSL sync state.
  const getLeftNavStatusLabel = (
    statusColor: NonNullable<LeftNavSidebarItem['statusColor']>,
  ): string => {
    switch (statusColor) {
      case 'gray':
        return t('settings.leftNav.statusDisabled');
      case 'orange':
        return t('settings.leftNav.statusIdle');
      case 'red':
        return t('settings.leftNav.statusError');
      default:
        return t('settings.leftNav.statusConnected');
    }
  };

  // Bottom sidebar entries reuse the top toolbar's visibility, status color
  // rules and saved drag order, rendered as vertical sidebar rows instead.
  const leftNavBottomItemByKey = new Map<string, LeftNavSidebarItem>();
  if (visibleTabs.includes('ssh') && sshConfig && sshStatus) {
    const sshSyncStatus =
      sshStatus.lastSyncStatus === 'success'
        ? 'success'
        : sshStatus.lastSyncStatus === 'error'
          ? 'error'
          : 'idle';
    const sshStatusColor = !sshConfig.enabled
      ? 'gray'
      : sshSyncStatus === 'error'
        ? 'red'
        : sshSyncStatus === 'idle'
          ? 'orange'
          : 'green';
    leftNavBottomItemByKey.set('ssh', {
      key: 'ssh',
      label: 'SSH',
      icon: <Terminal size={16} />,
      tooltip: t('settings.ssh.indicator.tooltip'),
      statusColor: sshStatusColor,
      statusLabel: getLeftNavStatusLabel(sshStatusColor),
      onClick: () => window.dispatchEvent(new CustomEvent('open-ssh-settings')),
    });
  }
  if (visibleTabs.includes('wsl') && isWindows && capabilities.supportsWsl) {
    const wslSyncStatus =
      loadError || status?.lastSyncStatus === 'error'
        ? 'error'
        : status?.lastSyncStatus === 'success'
          ? 'success'
          : 'idle';
    const wslStatusColor = !(config?.enabled ?? false)
      ? 'gray'
      : wslSyncStatus === 'error'
        ? 'red'
        : 'green';
    leftNavBottomItemByKey.set('wsl', {
      key: 'wsl',
      label: 'WSL',
      icon: <Server size={16} />,
      tooltip: t('settings.wsl.indicator.tooltip'),
      statusColor: wslStatusColor,
      statusLabel: getLeftNavStatusLabel(wslStatusColor),
      onClick: () => window.dispatchEvent(new CustomEvent('open-wsl-settings')),
    });
  }
  if (isSkillsVisible) {
    leftNavBottomItemByKey.set('skills', {
      key: 'skills',
      label: 'Skills',
      icon: <Sparkles size={16} />,
      active: isSkillsPage,
      onClick: () => navigate('/skills'),
    });
  }
  if (isMcpVisible) {
    leftNavBottomItemByKey.set('mcp', {
      key: 'mcp',
      label: 'MCP',
      icon: <MCP size={16} />,
      active: isMcpPage,
      onClick: () => navigate('/mcp'),
    });
  }
  if (isMiniBrowserVisible) {
    leftNavBottomItemByKey.set('miniBrowser', {
      key: 'miniBrowser',
      label: t('miniBrowser.button'),
      icon: <Globe size={16} />,
      active: isMiniBrowserPage,
      onClick: () => navigate('/mini-browser'),
    });
  }
  if (isGatewayVisible) {
    leftNavBottomItemByKey.set('gateway', {
      key: 'gateway',
      label: t('gateway.navLabel'),
      icon: <Network size={16} />,
      active: isGatewayPage && !isGatewayPathInTopTabs,
      onClick: () => {
        if (isGatewayPage && !isGatewayPathInTopTabs) {
          return;
        }
        navigate(getLastGatewayPath());
      },
    });
  }
  if (isPluginsVisible) {
    leftNavBottomItemByKey.set('plugins', {
      key: 'plugins',
      label: t('plugins.navLabel'),
      icon: <Blocks size={16} />,
      active: isPluginsPage && !isPluginsPathInTopTabs,
      onClick: () => {
        if (isPluginsPage && !isPluginsPathInTopTabs) {
          return;
        }
        navigate(getLastPluginsPath());
      },
    });
  }
  if (isImageVisible) {
    leftNavBottomItemByKey.set('image', {
      key: 'image',
      label: t('image.navLabel'),
      icon: <Image size={16} />,
      active: isImagePage,
      onClick: () => navigate('/images'),
    });
  }

  const leftNavBottomItems: LeftNavSidebarItem[] = [];
  for (const key of resolveRightToolbarOrder(isWindows, rightToolbarOrder)) {
    const item = leftNavBottomItemByKey.get(key);
    if (item) {
      leftNavBottomItems.push(item);
    }
  }
  const { collapsed: collapsedLeftNavItems, pinned: pinnedLeftNavItems } =
    partitionRightToolbarItems(leftNavBottomItems, collapsedToolbarTabs);

  const leftNavSettingsItem: LeftNavSidebarItem = {
    key: 'settings',
    label: t('modules.settings'),
    icon: <SettingOutlined style={{ fontSize: 16 }} />,
    active: isSettingsPage,
    onClick: () => navigate('/settings'),
  };

  return (
    <div
      className={`${styles.layout} ${useLeftNav ? styles.layoutLeftNav : ''}`}
      style={{ ['--content-top-offset' as any]: `${contentTopOffset}px` }}
    >
      {/* 全局拖拽区域（顶部 28px on macOS），避免上边框无法拖动 */}
      {DRAG_BAR_HEIGHT > 0 && (
        <div
          className={styles.dragBar}
          data-tauri-drag-region
          style={{ height: effectiveDragBarHeight }}
        >
          <img
            src="/tray-icon.png"
            alt="AI Toolbox"
            className={styles.dragBarIcon}
            data-tauri-drag-region
          />
        </div>
      )}

      {useLeftNav ? (
        <LeftNavSidebar
          collapsed={leftNavCollapsed}
          onToggleCollapsed={handleToggleLeftNavCollapsed}
          dragBarHeight={effectiveDragBarHeight}
          mainItems={leftNavMainItems}
          pinnedItems={pinnedLeftNavItems}
          collapsedItems={collapsedLeftNavItems}
          collapsedGroupExpanded={collapsedToolbarExpanded}
          onToggleCollapsedGroup={() => setCollapsedToolbarExpanded((expanded) => !expanded)}
          settingsItem={leftNavSettingsItem}
        />
      ) : showAppHeader ? (
        <header
          className={styles.header}
          data-tauri-drag-region
          style={{ top: 0, height: headerTotalHeight, paddingTop: effectiveDragBarHeight }}
        >
          <div className={styles.headerContent} data-tauri-drag-region>
            {showCodingTabs ? (
              <div className={styles.tabsArea} style={{ WebkitAppRegion: 'no-drag' } as any}>
                <div className={`${styles.tabsWrapper} ${isNonTabPage ? styles.noActiveTab : ''}`}>
                  <Tabs
                    activeKey={currentTabKey}
                    onChange={handleTabChange}
                    onTabClick={handleTabClick}
                    indicator={{
                      size: (origin) => origin - 14,
                      align: 'center',
                    }}
                    items={subTabs.map((tab) => ({
                      key: tab.key,
                      label: (
                        <span className={styles.tabLabel}>
                          {renderSubTabIcon(tab)}
                          <span>{tab.label ?? t(tab.labelKey)}</span>
                        </span>
                      ),
                    }))}
                  />
                </div>
              </div>
            ) : null}

            {/* Right - Actions */}
            <div className={styles.actionsArea} style={{ WebkitAppRegion: 'no-drag' } as any}>
              {/* Collapsed entries expand leftward from the fixed toggle button.
                  Hidden content is inert so it cannot receive keyboard focus. */}
              {collapsedToolbarItems.length > 0 && (
                <>
                  <div
                    className={`${styles.collapsedGroup} ${collapsedToolbarExpanded ? styles.collapsedGroupExpanded : ''}`}
                    aria-hidden={!collapsedToolbarExpanded}
                    inert={!collapsedToolbarExpanded ? true : undefined}
                  >
                    {collapsedToolbarItems.map((item, index) => (
                      <React.Fragment key={item.key}>
                        {index > 0 && <div className={styles.actionsDivider} />}
                        {item.node}
                      </React.Fragment>
                    ))}
                  </div>
                  <Tooltip title={collapsedToolbarToggleLabel}>
                    <button
                      type="button"
                      className={`${styles.collapsedToggle} ${collapsedToolbarExpanded ? styles.collapsedToggleExpanded : ''}`}
                      aria-expanded={collapsedToolbarExpanded}
                      aria-label={collapsedToolbarToggleLabel}
                      onClick={() => setCollapsedToolbarExpanded((expanded) => !expanded)}
                    >
                      <ChevronsLeft size={16} className={styles.collapsedToggleIcon} />
                    </button>
                  </Tooltip>
                  <div className={styles.actionsDivider} />
                </>
              )}

              {/* Always-pinned right-side entries */}
              {pinnedToolbarItems.map((item) => (
                <React.Fragment key={item.key}>
                  {item.node}
                  <div className={styles.actionsDivider} />
                </React.Fragment>
              ))}

              {/* Settings button */}
              <div
                className={`${styles.settingsBtn} ${isSettingsPage ? styles.active : ''}`}
                onClick={() => navigate('/settings')}
              >
                <SettingOutlined className={styles.settingsIcon} />
                <span className={styles.settingsText}>{t('modules.settings')}</span>
              </div>
            </div>
          </div>
        </header>
      ) : null}

      {/* Main content */}
      <main
        ref={mainRef}
        className={`${styles.main} ${useLeftNav ? styles.mainLeftNav : ''}`}
      >
        <div className={[
          styles.contentArea,
          routeChrome.contentPadding === 'compact' ? styles.contentAreaCompact : '',
          routeChrome.contentPadding === 'none' ? styles.contentAreaNone : '',
        ].filter(Boolean).join(' ')}
        >
          <KeepAliveOutlet routes={PAGE_ROUTES} max={12} scrollContainerRef={mainRef} />
        </div>
      </main>

      {/* WSL Sync Modal - only render on Windows */}
      {isWindows && capabilities.supportsWsl && (
        <WSLSyncModal open={wslModalOpen} onClose={() => setWslModalOpen(false)} />
      )}

      {/* SSH Sync Modal - all platforms */}
      <SSHSyncModal open={sshModalOpen} onClose={() => setSSHModalOpen(false)} />
    </div>
  );
};

export default MainLayout;
