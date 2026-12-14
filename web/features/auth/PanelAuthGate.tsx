import React from 'react';
import { Button, ConfigProvider, Spin, theme as antdTheme } from 'antd';
import zhCN from 'antd/locale/zh_CN';
import enUS from 'antd/locale/en_US';
import { useTranslation } from 'react-i18next';
import { ShieldAlert } from 'lucide-react';
import InlineNotice from '@/components/common/InlineNotice';
import { useRuntimeStore } from '@/stores/runtimeStore';
import { isWebRuntime } from '@/platform/runtimeCapabilities';
import PanelLoginPage from './PanelLoginPage';
import styles from './PanelAuthGate.module.less';

interface PanelAuthGateProps {
  children: React.ReactNode;
}

const antdLocales = {
  'zh-CN': zhCN,
  'en-US': enUS,
};

const useSystemTheme = (): 'light' | 'dark' => {
  const [resolved, setResolved] = React.useState<'light' | 'dark'>(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
      return 'light';
    }
    return window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
  });
  React.useEffect(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
    const media = window.matchMedia('(prefers-color-scheme: dark)');
    const handleChange = (event: MediaQueryListEvent) => {
      setResolved(event.matches ? 'dark' : 'light');
    };
    media.addEventListener('change', handleChange);
    return () => media.removeEventListener('change', handleChange);
  }, []);
  return resolved;
};

/**
 * Server/Docker authentication gate. In desktop builds it is a transparent
 * pass-through; it only kicks off capability loading in an effect.
 */
const PanelAuthGate: React.FC<PanelAuthGateProps> = ({ children }) => {
  const { t, i18n: i18nInstance } = useTranslation();
  const web = isWebRuntime();
  const systemTheme = useSystemTheme();
  const initRuntime = useRuntimeStore((state) => state.initRuntime);
  const refreshStatus = useRuntimeStore((state) => state.refreshStatus);
  const statusLoaded = useRuntimeStore((state) => state.statusLoaded);
  const statusError = useRuntimeStore((state) => state.statusError);
  const initialized = useRuntimeStore((state) => state.initialized);
  const authenticated = useRuntimeStore((state) => state.authenticated);

  React.useEffect(() => {
    void initRuntime();
  }, [initRuntime]);

  React.useEffect(() => {
    if (!web || authenticated) return;
    document.documentElement.setAttribute('data-theme', systemTheme);
  }, [web, authenticated, systemTheme]);

  // Desktop: zero-overhead transparent pass-through.
  if (!web) {
    return <>{children}</>;
  }

  // Authenticated: hand rendering and data-theme control back to the app's
  // own <Providers> / themeStore without nesting another ConfigProvider.
  if (authenticated) {
    return <>{children}</>;
  }

  const language = i18nInstance.language === 'zh-CN' ? 'zh-CN' : 'en-US';
  const antdLocale = antdLocales[language];
  const antdThemeConfig = {
    algorithm: systemTheme === 'dark' ? antdTheme.darkAlgorithm : antdTheme.defaultAlgorithm,
    token: { colorPrimary: '#1890ff' },
  };

  let content: React.ReactNode;
  if (!statusLoaded && !statusError) {
    content = (
      <div className={styles.center}>
        <Spin size="large" />
        <span className={styles.loadingText}>{t('auth.loadingStatus')}</span>
      </div>
    );
  } else if (!statusLoaded && statusError) {
    content = (
      <div className={styles.errorWrap}>
        <div className={styles.errorCard}>
          <div className={styles.errorTitle}>
            <ShieldAlert size={16} aria-hidden="true" />
            <span>{t('auth.statusLoadFailedTitle')}</span>
          </div>
          <InlineNotice
            type="error"
            title={t('auth.statusLoadFailed')}
            description={statusError}
          />
          <Button type="primary" onClick={() => void refreshStatus()}>
            {t('auth.retry')}
          </Button>
        </div>
      </div>
    );
  } else if (!initialized) {
    content = <PanelLoginPage mode="setup" />;
  } else {
    content = <PanelLoginPage mode="login" />;
  }

  return (
    <ConfigProvider locale={antdLocale} theme={antdThemeConfig}>
      {content}
    </ConfigProvider>
  );
};

export default PanelAuthGate;
