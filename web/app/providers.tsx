import React from 'react';
import { ConfigProvider, Spin, App, theme as antdTheme, Button, Modal, Typography, Space } from 'antd';
import type { ThemeConfig } from 'antd';
import zhCN from 'antd/locale/zh_CN';
import enUS from 'antd/locale/en_US';
import { listen } from '@tauri-apps/api/event';
import { TRAY_CONFIG_REFRESH_EVENT } from '@/constants/configEvents';
import UpdateProgressModal from '@/components/common/UpdateProgressModal';
import DeepLinkImportDialog from '@/features/shared/deepLink/DeepLinkImportDialog';
import ControlApiApprovalModal from '@/components/common/ControlApiApprovalModal';
import { useDeepLinkImport } from '@/features/shared/deepLink/useDeepLinkImport';
import type { DeepLinkErrorPayload } from '@/services/deeplinkApi';
import { useAppStore, useSettingsStore } from '@/stores';
import { isWebRuntime } from '@/platform/runtimeCapabilities';
import { useRuntimeStore } from '@/stores/runtimeStore';
import { useThemeStore } from '@/stores/themeStore';
import {
  checkForUpdates,
  openExternalUrl,
  setWindowBackgroundColor,
  installUpdate,
  loadCachedPresetModels,
  loadCachedNonChatPresetModels,
  fetchRemotePresetModels,
  fetchRemoteNonChatPresetModels,
  loadCachedModelsDevCatalog,
  refreshModelsDevCatalog,
  loadCachedGatewayProviderProfiles,
  fetchRemoteGatewayProviderProfiles,
  syncRemoteModelPricingInBackground,
  type ModelsDevCatalogPayload,
  type UpdateInfo,
} from '@/services';
import { restartApp } from '@/services/settingsApi';
import { formatUpdateFailureReason } from '@/utils/updateFailureReason';
import i18n from '@/i18n';

interface ProvidersProps {
  children: React.ReactNode;
}

const antdLocales = {
  'zh-CN': zhCN,
  'en-US': enUS,
};

const MODELS_DEV_CATALOG_MAX_AGE_MS = 6 * 60 * 60 * 1000;

// Keep these stacks identical to --font-sans / --font-mono in web/App.css.
const REFINED_FONT_SANS =
  "-apple-system, BlinkMacSystemFont, 'SF Pro Text', 'Segoe UI Variable Text', 'Segoe UI', 'Microsoft YaHei UI', 'Microsoft YaHei', system-ui, sans-serif";
const REFINED_FONT_MONO =
  "'Cascadia Mono', ui-monospace, 'SF Mono', Menlo, Consolas, 'Microsoft YaHei UI', 'Microsoft YaHei', monospace";

const refinedThemeBaseToken = {
  colorPrimary: '#1890ff',
  fontFamily: REFINED_FONT_SANS,
  fontFamilyCode: REFINED_FONT_MONO,
  fontSize: 13,
  borderRadius: 7,
  borderRadiusSM: 5,
  borderRadiusLG: 12,
  controlHeight: 28,
  controlHeightSM: 24,
  controlHeightLG: 32,
};

const isModelsDevCatalogStale = (payload: ModelsDevCatalogPayload | null): boolean => {
  if (!payload || payload.status.source === 'bundled' || !payload.status.updatedAt) {
    return true;
  }
  const updatedAtMs = Date.parse(payload.status.updatedAt);
  if (!Number.isFinite(updatedAtMs)) {
    return true;
  }
  return Date.now() - updatedAtMs > MODELS_DEV_CATALOG_MAX_AGE_MS;
};

/**
 * Inner component that uses App.useApp() to get theme-aware notification
 */
/**
 * Globally-mounted deep-link import dialog: listens for `deep-link-import` /
 * `deep-link-error` events from the backend and shows a confirmation modal
 * (with a masked API key) before persisting via `import_from_deeplink_unified`.
 * The hook marks the frontend listener ready and drains a cold-start pending
 * request after the listeners are attached.
 */
const DeepLinkImportMountContent: React.FC = () => {
  const { message } = App.useApp();

  const onError = React.useCallback(
    (error: DeepLinkErrorPayload) => {
      message.error(`${i18n.t('common.deepLink.parseError')}: ${error.error}`);
    },
    [message],
  );

  const { request, dismiss } = useDeepLinkImport(onError);

  return <DeepLinkImportDialog request={request} onDismiss={dismiss} />;
};

const DeepLinkImportMount: React.FC = () => {
  // `aitoolbox://` deep links only exist on the desktop host; the Docker/Web
  // build has no pending request to drain and must not invoke the desktop-only
  // listener-ready command on startup.
  if (isWebRuntime()) {
    return null;
  }
  return <DeepLinkImportMountContent />;
};

const AppInitializer: React.FC<{ children: React.ReactNode }> = ({ children }) => {
  const { notification, message } = App.useApp();
  const hasCheckedUpdate = React.useRef(false);
  const supportsDesktopUpdater = useRuntimeStore((state) => state.capabilities.supportsDesktopUpdater);

  // Update progress states
  const [updateModalOpen, setUpdateModalOpen] = React.useState(false);
  const [updateProgress, setUpdateProgress] = React.useState<number>(0);
  const [updateStatus, setUpdateStatus] = React.useState<string>('');
  const [updateSpeed, setUpdateSpeed] = React.useState<number>(0);
  const [updateDownloaded, setUpdateDownloaded] = React.useState<number>(0);
  const [updateTotal, setUpdateTotal] = React.useState<number>(0);

  // Listen for update download progress
  React.useEffect(() => {
    const unlisten = listen<{
      status: string;
      progress: number;
      downloaded: number;
      total: number;
      speed: number;
    }>('update-download-progress', (event) => {
      const { status, progress, downloaded, total, speed } = event.payload;
      setUpdateStatus(status);
      setUpdateProgress(progress);
      setUpdateSpeed(speed);
      setUpdateDownloaded(downloaded);
      setUpdateTotal(total);

      if (status === 'installing') {
        message.success(i18n.t('settings.about.downloadingComplete'));
      }
    });

    return () => {
      unlisten.then((fn) => fn()).catch(console.error);
    };
  }, [message]);

  const handleInstallUpdate = async (info: UpdateInfo) => {
    notification.destroy();

    if (info.signature && info.url) {
      // 打开更新进度模态框
      setUpdateModalOpen(true);
      setUpdateProgress(0);
      setUpdateStatus('started');
      setUpdateSpeed(0);
      setUpdateDownloaded(0);
      setUpdateTotal(0);

      try {
        await installUpdate();
        setUpdateModalOpen(false);
        Modal.success({
          title: i18n.t('settings.about.updateComplete'),
          content: i18n.t('settings.about.updateCompleteRestart'),
          okText: i18n.t('common.restart'),
          onOk: () => {
            restartApp();
          },
        });
      } catch (error) {
        console.error('Failed to install update:', error);
        setUpdateModalOpen(false);

        // Install failed: show the backend's reason instead of swallowing it,
        // and point at the release page rather than the Actions tab.
        const reason = formatUpdateFailureReason(error);
        Modal.error({
          title: i18n.t('settings.about.updateFailed'),
          content: (
            <div>
              <p>{i18n.t('settings.about.updateFailedMessage')}</p>
              {reason && (
                <p style={{ marginTop: 8, marginBottom: 0, wordBreak: 'break-word' }}>
                  <Typography.Text type="secondary">
                    {i18n.t('settings.about.updateFailedReason')}: {reason}
                  </Typography.Text>
                </p>
              )}
              <p style={{ marginTop: 8, marginBottom: 0 }}>
                <Typography.Link onClick={() => openExternalUrl(info.releaseUrl)}>
                  {i18n.t('settings.about.openDownloadPage')}
                </Typography.Link>
              </p>
            </div>
          ),
          okText: i18n.t('common.close'),
        });
      }
    } else if (info.releaseUrl) {
      try {
        await openExternalUrl(info.releaseUrl);
      } catch (error) {
        console.error('Failed to open release page:', error);
      }
    }
  };

  // Check for updates on app startup (at most once per hour)
  React.useEffect(() => {
    if (!supportsDesktopUpdater) return;
    if (hasCheckedUpdate.current) return;
    hasCheckedUpdate.current = true;

    const LAST_CHECK_KEY = 'lastUpdateCheckTime';
    const now = Date.now();
    const lastCheck = Number(localStorage.getItem(LAST_CHECK_KEY) || '0');
    // Skip rate limit in dev mode
    if (!import.meta.env.DEV && now - lastCheck < 3600000) return;

    const checkUpdate = async () => {
      try {
        const info = await checkForUpdates();
        localStorage.setItem(LAST_CHECK_KEY, String(now));
        if (info.hasUpdate) {
          notification.info({
            message: i18n.t('settings.about.newVersion'),
            description: info.scoopInstall
              ? i18n.t('settings.about.scoopUpdateHint', { version: info.latestVersion })
              : info.debInstall
                ? i18n.t('settings.about.debUpdateHint', { version: info.latestVersion })
                : i18n.t('settings.about.updateAvailable', { version: info.latestVersion }),
            btn: (
              <Space>
                <Button
                  size="small"
                  onClick={() => {
                    openExternalUrl(info.releaseUrl);
                    notification.destroy();
                  }}
                >
                  {i18n.t('settings.about.viewReleaseNotes')}
                </Button>
                {!info.scoopInstall && !info.debInstall && (
                  <Button type="primary" size="small" onClick={() => handleInstallUpdate(info)}>
                    {i18n.t('settings.about.goToDownload')}
                  </Button>
                )}
              </Space>
            ),
            duration: 10,
          });
        }
      } catch (error) {
        console.error('Auto check update failed:', error);
      }
    };

    checkUpdate();
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [notification, supportsDesktopUpdater]);

  // Keep a global fallback for tray-driven config changes so inactive pages and
  // subpanels that do not maintain their own listeners still resync to disk state.
  React.useEffect(() => {
    let unlisten: (() => void) | undefined;

    const setupListener = async () => {
      try {
        unlisten = await listen<string>('config-changed', async (event) => {
          if (event.payload === 'tray') {
            const refreshEvent = new CustomEvent(TRAY_CONFIG_REFRESH_EVENT, {
              cancelable: true,
            });
            window.dispatchEvent(refreshEvent);

            if (!refreshEvent.defaultPrevented) {
              window.location.reload();
            }
          }
        });
      } catch (error) {
        console.error('Failed to setup config change listener:', error);
      }
    };

    setupListener();

    return () => {
      if (unlisten) {
        unlisten();
      }
    };
  }, []);

  // The shared background scheduler refreshes remote resource caches and
  // broadcasts which keys changed; reload only the affected local caches.
  React.useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | undefined;

    const setupListener = async () => {
      try {
        const dispose = await listen<string[]>('remote-resources-refreshed', (event) => {
          const refreshed = Array.isArray(event.payload) ? event.payload : [];
          if (refreshed.includes('preset_models')) {
            void loadCachedPresetModels();
          }
          if (refreshed.includes('non_chat_preset_models')) {
            void loadCachedNonChatPresetModels();
          }
          if (refreshed.includes('gateway_provider_profiles')) {
            void loadCachedGatewayProviderProfiles();
          }
          if (refreshed.includes('models_dev_catalog')) {
            void loadCachedModelsDevCatalog();
          }
        });
        if (cancelled) {
          dispose();
        } else {
          unlisten = dispose;
        }
      } catch (error) {
        console.error('Failed to setup remote resource refresh listener:', error);
      }
    };

    setupListener();

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  return (
    <>
      {children}
      {/* Deep-link (`aitoolbox://`) provider import confirmation */}
      <DeepLinkImportMount />
      {/* Local Agent Control API approval gate */}
      <ControlApiApprovalModal />
      {/* Update Progress Modal */}
      <UpdateProgressModal
        open={updateModalOpen}
        progress={updateProgress}
        status={updateStatus}
        speed={updateSpeed}
        downloaded={updateDownloaded}
        total={updateTotal}
      />
    </>
  );
};

export const Providers: React.FC<ProvidersProps> = ({ children }) => {
  const { language, isInitialized: appInitialized, initApp } = useAppStore();
  const { isInitialized: settingsInitialized, initSettings } = useSettingsStore();
  const { mode, resolvedTheme, isInitialized: themeInitialized, initTheme, updateResolvedTheme } = useThemeStore();
  const runtimeMode = useRuntimeStore((state) => state.runtimeMode);

  const isLoading = !appInitialized || !settingsInitialized || !themeInitialized;
  const antdLocale = antdLocales[language];
  const modalConfig = React.useMemo(() => ({
    centered: true,
  }), []);
  const antdThemeConfig = React.useMemo<ThemeConfig>(() => {
    const algorithm = resolvedTheme === 'dark' ? antdTheme.darkAlgorithm : antdTheme.defaultAlgorithm;
    const isDark = resolvedTheme === 'dark';
    return {
      algorithm,
      token: {
        ...refinedThemeBaseToken,
        colorBgLayout: isDark ? '#1a1a1e' : '#f4f4f6',
        colorBgContainer: isDark ? '#232327' : '#ffffff',
        colorBgElevated: isDark ? '#2a2a30' : '#f9f9fb',
        colorBorder: isDark ? '#333339' : '#e3e3e8',
        colorBorderSecondary: isDark ? '#42424b' : '#d4d4dc',
        colorText: isDark ? '#ededf1' : '#1c1c21',
        colorTextSecondary: isDark ? '#b9b9c1' : '#4b4b53',
        colorTextTertiary: isDark ? '#94949f' : '#68686f',
      },
      components: {
        Button: {
          // Button-level primary only: keeps `<Button type="primary">` in step
          // with `AppButton variant="primary"` (white-text contrast 5.00:1
          // light / 5.19:1 dark) without shifting the global colorPrimary used
          // by Switch tracks, selected borders and focus rings.
          colorPrimary: isDark ? '#1668dc' : '#096dd9',
          colorPrimaryHover: isDark ? '#1554ad' : '#0958d9',
          colorPrimaryActive: isDark ? '#15417e' : '#0050b3',
          controlHeight: 28,
          controlHeightSM: 24,
          controlHeightLG: 32,
          contentFontSize: 12,
          contentFontSizeSM: 12,
          contentFontSizeLG: 13,
          borderRadius: 7,
          borderRadiusSM: 6,
          primaryShadow: 'none',
          defaultShadow: isDark ? 'none' : '0 1px 1px rgba(0, 0, 0, 0.04)',
        },
        Form: {
          // Compact baseline shared by every antd Form (antd default is 24px).
          // Feature modules must not re-declare `.ant-form-item` row spacing.
          itemMarginBottom: 14,
        },
        Input: {
          controlHeight: 28,
          controlHeightSM: 26,
          borderRadius: 7,
          borderRadiusSM: 6,
          fontSize: 12.5,
          inputFontSize: 12.5,
        },
        InputNumber: {
          controlHeight: 28,
          controlHeightSM: 26,
          borderRadius: 7,
          borderRadiusSM: 6,
          fontSize: 12.5,
          inputFontSize: 12.5,
        },
        Select: {
          controlHeight: 28,
          controlHeightSM: 26,
          borderRadius: 7,
          borderRadiusSM: 6,
          fontSize: 12.5,
          optionFontSize: 12.5,
        },
        Switch: {
          trackHeight: 19,
          trackMinWidth: 32,
          trackPadding: 2,
          handleSize: 15,
          trackHeightSM: 16,
          trackMinWidthSM: 28,
          handleSizeSM: 12,
        },
        Card: {
          borderRadiusLG: 12,
          headerFontSize: 14,
        },
        Descriptions: {
          // Bordered descriptions live inside modals/cards; keep their four
          // corners at the 8px inner-surface radius instead of 12px.
          borderRadiusLG: 8,
        },
        Table: {
          fontSize: 12.5,
          // Tables sit inside 12px cards; derive the table radius from 8px so
          // embedded tables stay proportionate to their container.
          headerBorderRadius: 8,
        },
        Tag: {
          borderRadiusSM: 5,
        },
        Modal: {
          borderRadiusLG: 12,
          titleFontSize: 15,
        },
      },
    };
  }, [resolvedTheme]);

  // Initialize app, settings and theme on mount
  React.useEffect(() => {
    const init = async () => {
      await initApp();
      await initSettings();
      await initTheme();
      // Load preset models: local cache first (fast), then remote (background)
      await loadCachedPresetModels();
      await loadCachedNonChatPresetModels();
      const cachedModelsDevCatalog = await loadCachedModelsDevCatalog();
      await loadCachedGatewayProviderProfiles();
      fetchRemotePresetModels();
      fetchRemoteNonChatPresetModels();
      if (isModelsDevCatalogStale(cachedModelsDevCatalog)) {
        refreshModelsDevCatalog().catch((error) => {
          console.warn('[ModelsDevCatalog] Background refresh failed:', error);
        });
      }
      fetchRemoteGatewayProviderProfiles();
      syncRemoteModelPricingInBackground();
    };
    init();
  }, [initApp, initSettings, initTheme]);

  // Listen for system theme changes
  React.useEffect(() => {
    if (!themeInitialized) return;

    const mediaQuery = window.matchMedia('(prefers-color-scheme: dark)');

    const handleChange = (e: MediaQueryListEvent) => {
      if (mode === 'system') {
        updateResolvedTheme(e.matches ? 'dark' : 'light');
      }
    };

    mediaQuery.addEventListener('change', handleChange);
    return () => mediaQuery.removeEventListener('change', handleChange);
  }, [mode, themeInitialized, updateResolvedTheme]);

  // Apply data-theme attribute to document
  React.useEffect(() => {
    if (themeInitialized) {
      document.documentElement.setAttribute('data-theme', resolvedTheme);
    }
  }, [resolvedTheme, themeInitialized]);

  // Set window background color for macOS titlebar
  React.useEffect(() => {
    if (themeInitialized && runtimeMode === 'desktop') {
      // Light theme: #ffffff; dark theme: #232327
      const bgColor = resolvedTheme === 'dark'
        ? { r: 35, g: 35, b: 39 }
        : { r: 255, g: 255, b: 255 };
      setWindowBackgroundColor(bgColor.r, bgColor.g, bgColor.b).catch(console.error);
    }
  }, [resolvedTheme, themeInitialized, runtimeMode]);

  // Sync i18n language when app language changes
  React.useEffect(() => {
    if (appInitialized && i18n.language !== language) {
      i18n.changeLanguage(language);
    }
    document.documentElement.lang = language;
  }, [language, appInitialized]);

  React.useEffect(() => {
    ConfigProvider.config({
      holderRender: (modalChildren) => (
        <ConfigProvider
          locale={antdLocale}
          modal={modalConfig}
          theme={antdThemeConfig}
        >
          {modalChildren}
        </ConfigProvider>
      ),
    });

    return () => {
      ConfigProvider.config({ holderRender: undefined });
    };
  }, [antdLocale, antdThemeConfig, modalConfig]);

  if (isLoading) {
    return (
      <div
        style={{
          display: 'flex',
          justifyContent: 'center',
          alignItems: 'center',
          height: '100vh',
          width: '100vw',
        }}
      >
        <Spin size="large" />
      </div>
    );
  }

  return (
    <ConfigProvider
      locale={antdLocale}
      modal={modalConfig}
      theme={antdThemeConfig}
    >
      <App>
        <AppInitializer>
          {children}
        </AppInitializer>
      </App>
    </ConfigProvider>
  );
};
