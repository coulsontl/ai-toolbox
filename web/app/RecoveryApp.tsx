import React from 'react';
import { ConfigProvider, App, Spin, Modal, Typography, Button, Space, Select, Input } from 'antd';
import zhCN from 'antd/locale/zh_CN';
import enUS from 'antd/locale/en_US';
import { listen } from '@tauri-apps/api/event';
import i18n, { detectLanguageSync } from '@/i18n';
import {
  checkForUpdates,
  installUpdate,
  openExternalUrl,
  exitApp,
  continueStartupWithoutPreMigrationBackup,
  LATEST_RELEASE_URL,
  type StartupRecoveryKind,
} from '@/services';
import { restartApp } from '@/services/settingsApi';
import { formatUpdateFailureReason } from '@/utils/updateFailureReason';
import {
  UPDATE_GITHUB_MIRROR_CUSTOM_VALUE,
  UPDATE_GITHUB_MIRROR_PRESETS,
  normalizeUpdateGithubMirror,
} from '@/utils/updateGithubMirror';
import UpdateProgressModal from '@/components/common/UpdateProgressModal';
import { buildAntdTheme } from '@/styles/themeTokens';

const { Title, Paragraph } = Typography;

const antdLocales = {
  'zh-CN': zhCN,
  'en-US': enUS,
};

/** Detect system theme without the database (recovery mode). */
function detectSystemTheme(): 'light' | 'dark' {
  if (typeof window !== 'undefined' && window.matchMedia) {
    return window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
  }
  return 'light';
}

/**
 * Minimal recovery shell rendered when the SQLite database cannot be opened.
 *
 * Mirrors the normal `Providers` ConfigProvider setup (locale + theme
 * algorithm + `data-theme`) but skips every database-dependent init effect.
 * Which screen is shown depends on the recovery kind: schema-too-new runs the
 * auto-updater with a manual-download fallback; a failed pre-migration backup
 * offers retry, continue-without-backup, or exit. No DB access happens anywhere
 * in this tree.
 */
const RecoveryApp: React.FC<{ errorMessage: string; kind?: StartupRecoveryKind }> = ({
  errorMessage,
  kind = 'schema_too_new',
}) => {
  const language = React.useMemo(detectLanguageSync, []);
  const [resolvedTheme, setResolvedTheme] = React.useState(detectSystemTheme);

  React.useEffect(() => {
    document.documentElement.setAttribute('data-theme', resolvedTheme);
  }, [resolvedTheme]);

  // `index.html` ships `lang="en"`, and `Providers` is not mounted in recovery
  // mode, so the attribute has to be set here too or a Chinese screen would be
  // annotated as English.
  React.useEffect(() => {
    document.documentElement.lang = language;
  }, [language]);

  React.useEffect(() => {
    if (!window.matchMedia) return;
    const mediaQuery = window.matchMedia('(prefers-color-scheme: dark)');
    const handleChange = (e: MediaQueryListEvent) => setResolvedTheme(e.matches ? 'dark' : 'light');
    mediaQuery.addEventListener('change', handleChange);
    return () => mediaQuery.removeEventListener('change', handleChange);
  }, []);

  const antdLocale = antdLocales[language];
  const antdThemeConfig = React.useMemo(() => buildAntdTheme(resolvedTheme), [resolvedTheme]);

  return (
    <ConfigProvider locale={antdLocale} theme={antdThemeConfig}>
      <App>
        {kind === 'pre_migration_backup_failed' ? (
          <PreMigrationBackupFailedScreen errorMessage={errorMessage} />
        ) : (
          <RecoveryUpdateScreen errorMessage={errorMessage} />
        )}
      </App>
    </ConfigProvider>
  );
};

/** Compact recovery card shown when the mandatory pre-migration backup failed. */
const PreMigrationBackupFailedScreen: React.FC<{ errorMessage: string }> = ({
  errorMessage,
}) => {
  const { message: messageApi } = App.useApp();
  const [continuing, setContinuing] = React.useState(false);
  const [retrying, setRetrying] = React.useState(false);
  const [actionError, setActionError] = React.useState('');
  const busy = continuing || retrying;

  const reportActionFailure = React.useCallback(
    (error: unknown) => {
      console.error('Pre-migration backup recovery action failed:', error);
      const detail = error instanceof Error ? error.message : String(error);
      const label = i18n.t('recovery.preMigrationBackupFailed.actionFailed');
      setActionError(detail ? `${label}: ${detail}` : label);
      messageApi.error(label);
    },
    [messageApi],
  );

  const handleContinueWithoutBackup = React.useCallback(async () => {
    setContinuing(true);
    setActionError('');
    try {
      await continueStartupWithoutPreMigrationBackup();
      // On success the backend restarts the app and exits this process; keep
      // the button in its loading state until that happens.
    } catch (error) {
      reportActionFailure(error);
      setContinuing(false);
    }
  }, [reportActionFailure]);

  const handleRetry = React.useCallback(async () => {
    setRetrying(true);
    setActionError('');
    try {
      await restartApp();
    } catch (error) {
      reportActionFailure(error);
      setRetrying(false);
    }
  }, [reportActionFailure]);

  return (
    <div
      style={{
        minHeight: '100vh',
        display: 'flex',
        justifyContent: 'center',
        alignItems: 'center',
        padding: 24,
        background: 'var(--color-bg-layout)',
      }}
    >
      <div
        style={{
          width: '100%',
          maxWidth: 560,
          display: 'flex',
          flexDirection: 'column',
          gap: 12,
          padding: 24,
          background: 'var(--color-bg-container)',
          border: '1px solid var(--color-border-card)',
          borderRadius: 12,
          boxShadow: 'var(--color-shadow-secondary)',
        }}
      >
        <Title level={4} style={{ margin: 0 }}>
          {i18n.t('recovery.preMigrationBackupFailed.title')}
        </Title>
        <Paragraph type="secondary" style={{ marginBottom: 0 }}>
          {i18n.t('recovery.preMigrationBackupFailed.description')}
        </Paragraph>
        <ul
          style={{
            margin: 0,
            paddingLeft: 20,
            color: 'var(--color-text-secondary)',
            lineHeight: 1.7,
          }}
        >
          <li>{i18n.t('recovery.preMigrationBackupFailed.checkDiskSpace')}</li>
          <li>{i18n.t('recovery.preMigrationBackupFailed.checkPermissions')}</li>
        </ul>
        <div
          style={{
            padding: '8px 12px',
            borderRadius: 8,
            fontSize: 13,
            lineHeight: 1.5,
            color: 'var(--color-status-warning)',
            background: 'var(--color-status-warning-bg)',
            border: '1px solid var(--color-status-warning-border)',
          }}
        >
          {i18n.t('recovery.preMigrationBackupFailed.continueWarning')}
        </div>
        <Paragraph
          type="secondary"
          style={{
            marginBottom: 0,
            padding: '8px 12px',
            borderRadius: 8,
            fontSize: 12,
            wordBreak: 'break-word',
            whiteSpace: 'pre-wrap',
            background: 'var(--color-bg-layout)',
            border: '1px solid var(--color-border-card-subtle)',
          }}
        >
          {errorMessage}
        </Paragraph>
        {actionError && (
          <Typography.Text type="danger" role="alert" style={{ fontSize: 12 }}>
            {actionError}
          </Typography.Text>
        )}
        <Space wrap style={{ marginTop: 4 }}>
          <Button type="primary" loading={retrying} disabled={busy} onClick={() => void handleRetry()}>
            {i18n.t('recovery.retry')}
          </Button>
          <Button loading={continuing} disabled={busy} onClick={() => void handleContinueWithoutBackup()}>
            {i18n.t('recovery.preMigrationBackupFailed.continueWithoutBackup')}
          </Button>
          <Button danger disabled={busy} onClick={() => exitApp()}>
            {i18n.t('recovery.exit')}
          </Button>
        </Space>
      </div>
    </div>
  );
};

/** Auto-upgrade screen: check → download → install → restart. */
const RecoveryUpdateScreen: React.FC<{ errorMessage: string }> = ({ errorMessage }) => {
  const { message: messageApi } = App.useApp();
  const [modalOpen, setModalOpen] = React.useState(false);
  const [progress, setProgress] = React.useState(0);
  const [status, setStatus] = React.useState('started');
  const [speed, setSpeed] = React.useState(0);
  const [downloaded, setDownloaded] = React.useState(0);
  const [total, setTotal] = React.useState(0);

  // Listen for download progress (emitted by the backend install_update flow).
  React.useEffect(() => {
    const unlisten = listen<{
      status: string;
      progress: number;
      downloaded: number;
      total: number;
      speed: number;
    }>('update-download-progress', (event) => {
      const { status: s, progress: p, downloaded: d, total: t, speed: sp } = event.payload;
      setStatus(s);
      setProgress(p);
      setSpeed(sp);
      setDownloaded(d);
      setTotal(t);
      if (s === 'installing') {
        messageApi.success(i18n.t('settings.about.downloadingComplete'));
      }
    });
    return () => {
      unlisten.then((fn) => fn()).catch(console.error);
    };
  }, [messageApi]);

  // Recovery screen phases:
  // - checking: querying GitHub for the latest release
  // - ready: an update is available, awaiting the user's click to start
  // - noUpdate: already on the latest version, can only download manually
  // - checkFailed: update check errored, can retry or download manually
  // - downloading: install in progress (progress modal shown)
  // - installFailed: install errored, can retry the install or download manually
  const [phase, setPhase] = React.useState<
    'checking' | 'ready' | 'noUpdate' | 'checkFailed' | 'downloading' | 'installFailed'
  >('checking');
  const [latestVersion, setLatestVersion] = React.useState<string>('');
  const [scoopManaged, setScoopManaged] = React.useState(false);
  const [debManaged, setDebManaged] = React.useState(false);
  const [checkError, setCheckError] = React.useState('');
  const [installError, setInstallError] = React.useState('');
  // `forceBeta` is only ever true when the user pressed "Try beta" here. The
  // `receive_beta_updates` preference lives in the database this screen cannot
  // open (its schema is too new), so the user has to opt into the beta channel
  // explicitly — and the same flag must drive the install, which re-selects
  // the channel on the backend.
  const [forceBeta, setForceBeta] = React.useState(false);
  const [betaCheckFailed, setBetaCheckFailed] = React.useState(false);
  // Similarly, the persisted `update_github_mirror` setting is unreadable in
  // recovery mode; keep an ephemeral selection in component state and forward
  // it to both check and install via `mirrorOverride`.
  const [mirrorSelectValue, setMirrorSelectValue] = React.useState<string>('');
  const [customMirrorInput, setCustomMirrorInput] = React.useState<string>('');
  const [customMirrorError, setCustomMirrorError] = React.useState<string | null>(null);

  const mirrorOptions = React.useMemo(
    () => [
      { value: '', label: i18n.t('settings.about.updateMirrorDirect') },
      ...UPDATE_GITHUB_MIRROR_PRESETS.map((preset) => ({
        value: preset.value,
        label: preset.label,
      })),
      { value: UPDATE_GITHUB_MIRROR_CUSTOM_VALUE, label: i18n.t('settings.about.updateMirrorCustom') },
    ],
    [],
  );

  const resolveActiveMirror = React.useCallback(
    (selectValue: string, customValue: string): { ok: true; mirror: string } | { ok: false } => {
      if (selectValue !== UPDATE_GITHUB_MIRROR_CUSTOM_VALUE) {
        setCustomMirrorError(null);
        return { ok: true, mirror: selectValue };
      }

      const normalized = normalizeUpdateGithubMirror(customValue);
      if (!normalized.ok) {
        setCustomMirrorError(
          normalized.error === 'insecureProtocol'
            ? i18n.t('settings.about.updateMirrorInvalidProtocol')
            : i18n.t('settings.about.updateMirrorInvalidUrl'),
        );
        return { ok: false };
      }

      setCustomMirrorError(null);
      setCustomMirrorInput(normalized.value);
      return { ok: true, mirror: normalized.value };
    },
    [],
  );

  const runCheck = React.useCallback(
    async (withBeta = false) => {
      const resolved = resolveActiveMirror(mirrorSelectValue, customMirrorInput);
      if (!resolved.ok) {
        return;
      }

      setForceBeta(withBeta);
      setBetaCheckFailed(false);
      setCheckError('');
      setPhase('checking');
      try {
        const info = await checkForUpdates({
          forceBeta: withBeta,
          mirrorOverride: resolved.mirror,
        });
        if (info.hasUpdate && info.signature && info.url) {
          setLatestVersion(info.latestVersion);
          setPhase('ready');
        } else {
          // Package-managed installs (Scoop / deb) report hasUpdate but no
          // installer payload (dropped by the backend); surface a package-specific
          // hint instead of the misleading "already latest" message.
          setScoopManaged(Boolean(info.hasUpdate && info.scoopInstall));
          setDebManaged(Boolean(info.hasUpdate && info.debInstall));
          setPhase('noUpdate');
        }
      } catch (error) {
        console.error('Recovery update check failed:', error);
        // A forced beta fetch fails loudly on purpose: falling back to "already
        // up to date" would tell the user there is nothing left to try while the
        // stable channel is known to be unable to open their data.
        setBetaCheckFailed(withBeta);
        setCheckError(formatUpdateFailureReason(error));
        setPhase('checkFailed');
      }
    },
    [resolveActiveMirror, mirrorSelectValue, customMirrorInput],
  );

  // Check for updates once on mount — do NOT auto-start the install. The user
  // must explicitly click "Upgrade now" so we never download/replace the app
  // without consent.
  const hasInitialChecked = React.useRef(false);
  React.useEffect(() => {
    if (hasInitialChecked.current) return;
    hasInitialChecked.current = true;
    void runCheck(false);
  }, [runCheck]);

  const startInstall = React.useCallback(async () => {
    const resolved = resolveActiveMirror(mirrorSelectValue, customMirrorInput);
    if (!resolved.ok) {
      return;
    }

    setModalOpen(true);
    setProgress(0);
    setStatus('started');
    setSpeed(0);
    setDownloaded(0);
    setTotal(0);
    setPhase('downloading');
    try {
      await installUpdate({ forceBeta, mirrorOverride: resolved.mirror });
      setModalOpen(false);
      Modal.success({
        title: i18n.t('settings.about.updateComplete'),
        content: i18n.t('settings.about.updateCompleteRestart'),
        okText: i18n.t('common.restart'),
        onOk: () => restartApp(),
      });
    } catch (error) {
      console.error('Recovery auto-update failed:', error);
      setModalOpen(false);
      setInstallError(formatUpdateFailureReason(error));
      setPhase('installFailed');
    }
    // `forceBeta` and the active mirror state are real dependencies: flipping
    // either before clicking "Upgrade now" must reach the backend install call.
  }, [forceBeta, mirrorSelectValue, customMirrorInput, resolveActiveMirror]);

  return (
    <div
      style={{
        minHeight: '100vh',
        display: 'flex',
        flexDirection: 'column',
        justifyContent: 'center',
        alignItems: 'center',
        padding: 24,
        gap: 16,
      }}
    >
      <Title level={3}>{i18n.t('recovery.title')}</Title>
      <Paragraph
        type="secondary"
        style={{ maxWidth: 560, whiteSpace: 'pre-wrap', textAlign: 'center' }}
      >
        {errorMessage}
      </Paragraph>

      {phase === 'checking' && (
        <Space>
          <Spin />
          <span style={{ color: 'var(--color-text-secondary)' }}>
            {i18n.t('recovery.checkingLatest')}
          </span>
        </Space>
      )}

      {phase === 'ready' && (
        <Paragraph style={{ textAlign: 'center', marginBottom: 0 }}>
          {i18n.t('recovery.newVersionAvailable', { version: latestVersion })}
        </Paragraph>
      )}

      {phase === 'noUpdate' && (
        <Paragraph
          type={scoopManaged || debManaged ? 'warning' : 'secondary'}
          style={{ textAlign: 'center', marginBottom: 0 }}
        >
          {scoopManaged
            ? i18n.t('recovery.scoopUpdateHint', { version: latestVersion })
            : debManaged
              ? i18n.t('recovery.debUpdateHint', { version: latestVersion })
              : i18n.t('recovery.alreadyLatest')}
        </Paragraph>
      )}

      {phase === 'checkFailed' && (
        <Paragraph type="warning" style={{ textAlign: 'center', marginBottom: 0, maxWidth: 560 }}>
          {betaCheckFailed ? i18n.t('recovery.betaUpdateFailed') : i18n.t('recovery.checkFailed')}
          {checkError && (
            <span style={{ display: 'block', marginTop: 8, wordBreak: 'break-word' }}>
              {i18n.t('recovery.checkFailedReason')}: {checkError}
            </span>
          )}
        </Paragraph>
      )}

      {phase === 'installFailed' && (
        <Paragraph type="danger" style={{ textAlign: 'center', marginBottom: 0, maxWidth: 560 }}>
          {i18n.t('recovery.updateFailedMessage')}
          {installError && (
            <span style={{ display: 'block', marginTop: 8, wordBreak: 'break-word' }}>
              {i18n.t('recovery.updateFailedReason')}: {installError}
            </span>
          )}
        </Paragraph>
      )}

      <div
        style={{
          width: '100%',
          maxWidth: 560,
          display: 'flex',
          flexDirection: 'column',
          gap: 4,
        }}
      >
        <div
          style={{
            display: 'flex',
            justifyContent: 'center',
            alignItems: 'center',
            gap: 8,
            flexWrap: 'wrap',
          }}
        >
          <Typography.Text type="secondary" style={{ flexShrink: 0 }}>
            {i18n.t('recovery.updateMirrorLabel')}
          </Typography.Text>
          {mirrorSelectValue === UPDATE_GITHUB_MIRROR_CUSTOM_VALUE && (
            <Input
              value={customMirrorInput}
              disabled={phase === 'checking' || modalOpen}
              status={customMirrorError ? 'error' : undefined}
              onChange={(e) => {
                setCustomMirrorInput(e.target.value);
                if (customMirrorError) {
                  setCustomMirrorError(null);
                }
              }}
              placeholder={i18n.t('settings.about.updateMirrorPlaceholder')}
              allowClear
              style={{ width: 240, minWidth: 160 }}
            />
          )}
          <Select
            value={mirrorSelectValue}
            disabled={phase === 'checking' || modalOpen}
            onChange={(value: string) => {
              setMirrorSelectValue(value);
              setCustomMirrorError(null);
            }}
            style={{ width: 220, flexShrink: 0 }}
            options={mirrorOptions}
          />
        </div>
        {mirrorSelectValue === UPDATE_GITHUB_MIRROR_CUSTOM_VALUE && customMirrorError && (
          <Typography.Text type="danger" role="alert" style={{ fontSize: 12, textAlign: 'center' }}>
            {customMirrorError}
          </Typography.Text>
        )}
      </div>

      <Space>
        {(phase === 'ready' || phase === 'installFailed') && (
          <Button type="primary" loading={modalOpen} onClick={startInstall}>
            {i18n.t('recovery.upgradeNow')}
          </Button>
        )}
        {phase === 'checkFailed' && (
          // Retry keeps whichever channel produced the failure: a failed beta
          // check must not silently fall back to the stable-only check.
          <Button onClick={() => void runCheck(forceBeta)}>{i18n.t('recovery.retry')}</Button>
        )}
        {/*
          The stable channel having nothing newer is exactly the state where the
          beta channel is the only way out: the schema is too new for the latest
          stable, so the rolling beta is the one build that can open this data.
          Hidden once the beta channel was tried and once the install is known
          to be package-managed (Scoop / deb can only upgrade the stable build).
        */}
        {phase === 'noUpdate' && !forceBeta && !scoopManaged && !debManaged && (
          <Button onClick={() => void runCheck(true)}>{i18n.t('recovery.tryBeta')}</Button>
        )}
        <Button onClick={() => openExternalUrl(LATEST_RELEASE_URL)}>
          {i18n.t('recovery.openDownloadPage')}
        </Button>
        <Button danger onClick={() => exitApp()}>
          {i18n.t('recovery.exit')}
        </Button>
      </Space>

      <UpdateProgressModal
        open={modalOpen}
        progress={progress}
        status={status}
        speed={speed}
        downloaded={downloaded}
        total={total}
      />
    </div>
  );
};

export default RecoveryApp;
