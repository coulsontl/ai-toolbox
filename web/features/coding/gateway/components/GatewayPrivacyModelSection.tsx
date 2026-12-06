import React from 'react';
import { Alert, Button, Progress, Select, Slider, Switch, Tag, Typography } from 'antd';
import { Download, RefreshCw } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  DEFAULT_GATEWAY_PRIVACY_MODEL,
  DEFAULT_GATEWAY_PRIVACY_MODEL_SCORE,
  downloadGatewayPrivacyModel,
  getGatewayPrivacyModelCatalog,
  getGatewayPrivacyModelStatus,
  type GatewayPrivacyModelCatalog,
  type GatewayPrivacyModelEntry,
  type GatewayPrivacyModelSettings,
  type GatewayPrivacyModelState,
  type GatewayPrivacyModelStatus,
} from '@/services/gatewayPrivacyApi';
import {
  privacyModelScore,
  privacyModelSelectValue,
} from '../utils/gatewayPrivacyModel';
import styles from './GatewayPrivacySettings.module.less';

const POLL_INTERVAL_MS = 500;
const BYTES_PER_MB = 1024 * 1024;

const formatMegabytes = (bytes: number) => (bytes / BYTES_PER_MB).toFixed(1);

interface Props {
  model: GatewayPrivacyModelSettings;
  modelScores: Record<string, number>;
  disabled: boolean;
  onToggle: (enabled: boolean) => void;
  onSelect: (modelId: string) => void;
  onScoreChange: (modelId: string, score: number) => void;
}

const GatewayPrivacyModelSection: React.FC<Props> = ({
  model,
  modelScores,
  disabled,
  onToggle,
  onSelect,
  onScoreChange,
}) => {
  const { t } = useTranslation();
  const selectedId = privacyModelSelectValue(model);
  const builtinSelected = selectedId === DEFAULT_GATEWAY_PRIVACY_MODEL;
  const [catalog, setCatalog] = React.useState<GatewayPrivacyModelCatalog | null>(null);
  const [catalogLoading, setCatalogLoading] = React.useState(true);
  const [catalogError, setCatalogError] = React.useState<string | null>(null);
  const [status, setStatus] = React.useState<GatewayPrivacyModelStatus | null>(null);
  const [statusLoading, setStatusLoading] = React.useState(true);
  const [statusError, setStatusError] = React.useState<string | null>(null);
  const [downloading, setDownloading] = React.useState(false);
  const [downloadError, setDownloadError] = React.useState<string | null>(null);
  const mounted = React.useRef(true);
  const downloadingRef = React.useRef(false);
  const pollTimer = React.useRef<number | null>(null);

  const stopPolling = React.useCallback(() => {
    if (pollTimer.current !== null) {
      window.clearInterval(pollTimer.current);
      pollTimer.current = null;
    }
  }, []);

  const readCatalog = React.useCallback(async () => {
    setCatalogLoading(true);
    try {
      const next = await getGatewayPrivacyModelCatalog();
      if (!mounted.current) return;
      setCatalog(next);
      setCatalogError(null);
    } catch (error) {
      if (!mounted.current) return;
      setCatalogError(String(error));
    } finally {
      if (mounted.current) setCatalogLoading(false);
    }
  }, []);

  const readStatus = React.useCallback(async (): Promise<GatewayPrivacyModelStatus | null> => {
    try {
      const next = await getGatewayPrivacyModelStatus();
      if (!mounted.current) return null;
      setStatus(next);
      setStatusError(null);
      return next;
    } catch (error) {
      if (!mounted.current) return null;
      setStatusError(String(error));
      return null;
    }
  }, []);

  const startPolling = React.useCallback(() => {
    if (pollTimer.current !== null) return;
    pollTimer.current = window.setInterval(() => {
      void (async () => {
        const next = await readStatus();
        if (!mounted.current) return;
        // A running download keeps polling until its request settles; a status
        // that was already `downloading` on mount stops once the state changes.
        if (!downloadingRef.current && next && next.state !== 'downloading') stopPolling();
      })();
    }, POLL_INTERVAL_MS);
  }, [readStatus, stopPolling]);

  React.useEffect(() => {
    mounted.current = true;
    void readCatalog();
    return () => {
      mounted.current = false;
      stopPolling();
    };
  }, [readCatalog, stopPolling]);

  // The built-in status command only drives the built-in model, so it is not
  // polled while a plugin model is selected.
  React.useEffect(() => {
    if (!builtinSelected) {
      stopPolling();
      return undefined;
    }
    void (async () => {
      setStatusLoading(true);
      const next = await readStatus();
      if (!mounted.current) return;
      setStatusLoading(false);
      if (next?.state === 'downloading') startPolling();
    })();
    return stopPolling;
  }, [builtinSelected, readStatus, startPolling, stopPolling]);

  const retryStatus = async () => {
    if (disabled) return;
    setStatusError(null);
    const next = await readStatus();
    if (!mounted.current) return;
    setStatusLoading(false);
    if (next?.state === 'downloading') startPolling();
  };

  const refreshCatalog = async () => {
    if (disabled) return;
    await readCatalog();
    if (builtinSelected) await readStatus();
  };

  const download = async () => {
    if (disabled || downloadingRef.current) return;
    downloadingRef.current = true;
    setDownloading(true);
    setDownloadError(null);
    startPolling();
    try {
      await downloadGatewayPrivacyModel();
    } catch (error) {
      if (mounted.current) setDownloadError(String(error));
    } finally {
      downloadingRef.current = false;
      stopPolling();
      if (mounted.current) {
        setDownloading(false);
        await readStatus();
      }
    }
  };

  const isDownloading = downloading || status?.state === 'downloading';
  const percent = status && status.totalBytes > 0
    ? Math.min(100, Math.max(0, (status.downloadedBytes / status.totalBytes) * 100))
    : 0;

  const models = catalog?.models ?? [];
  const builtinModels = models.filter((entry) => entry.source === 'builtin');
  const pluginModels = models.filter((entry) => entry.source === 'plugin');
  const selectedEntry = models.find((entry) => entry.id === selectedId) ?? null;
  const selectedUnavailable = catalog !== null && selectedEntry === null;
  const score = privacyModelScore(
    modelScores,
    selectedId,
    selectedEntry?.minScore ?? DEFAULT_GATEWAY_PRIVACY_MODEL_SCORE,
  );
  const builtinOptions = builtinModels.length > 0
    ? builtinModels.map((entry) => ({ value: entry.id, label: entry.name }))
    : [{ value: DEFAULT_GATEWAY_PRIVACY_MODEL, label: t('gateway.privacy.model.astrlinkName') }];
  const modelOptions = [
    { label: t('gateway.privacy.model.builtinGroup'), options: builtinOptions },
    ...(pluginModels.length > 0
      ? [{
        label: t('gateway.privacy.model.pluginGroup'),
        options: pluginModels.map((entry) => ({ value: entry.id, label: entry.name })),
      }]
      : []),
  ];

  const renderStatusTag = (state: GatewayPrivacyModelState) => {
    switch (state) {
      case 'downloading':
        return <Tag color="processing">{t('gateway.privacy.model.status.downloading')}</Tag>;
      case 'runtime_missing':
        return <Tag color="warning">{t('gateway.privacy.model.status.runtime_missing')}</Tag>;
      case 'ready':
        return <Tag color="success">{t('gateway.privacy.model.status.ready')}</Tag>;
      case 'error':
        return <Tag color="error">{t('gateway.privacy.model.status.error')}</Tag>;
      case 'absent':
        return <Tag>{t('gateway.privacy.model.status.absent')}</Tag>;
      default:
        return <Tag>{t('gateway.privacy.model.status.unknown')}</Tag>;
    }
  };

  const renderModelStateTag = (entry: GatewayPrivacyModelEntry) => {
    // Plugin weights are shipped by the plugin, so a failed state means the
    // file is missing rather than that a download failed.
    if (entry.source === 'plugin' && entry.state === 'error') {
      return <Tag color="error">{t('gateway.privacy.model.weightsMissing')}</Tag>;
    }
    return renderStatusTag(entry.state);
  };

  return (
    <div className={styles.list}>
      <div className={styles.modelHeading}>
        <span className={styles.label}>{t('gateway.privacy.model.title')}</span>
        <p className={styles.helper}>{t('gateway.privacy.model.description')}</p>
      </div>

      <div className={styles.optionRow}>
        <div className={styles.grow}>
          <span id="privacy-model-enable">{t('gateway.privacy.model.enable')}</span>
          {builtinSelected && (
            <p className={styles.helper}>{t('gateway.privacy.model.sizeHint')}</p>
          )}
        </div>
        <Switch
          size="small"
          aria-labelledby="privacy-model-enable"
          disabled={disabled}
          checked={model.enabled}
          onChange={onToggle}
        />
      </div>

      <div className={styles.field}>
        <span id="privacy-model-select-label">{t('gateway.privacy.model.name')}</span>
        <div className={styles.modelSelectRow}>
          <Select
            size="small"
            value={selectedId}
            options={modelOptions}
            disabled={disabled || (catalogLoading && catalog === null)}
            aria-labelledby="privacy-model-select-label"
            onChange={onSelect}
          />
          <Button
            size="small"
            icon={<RefreshCw size={12} aria-hidden="true" />}
            disabled={disabled}
            loading={catalogLoading}
            onClick={() => { void refreshCatalog(); }}
          >
            {t('gateway.privacy.model.refreshCatalog')}
          </Button>
        </div>
      </div>

      {catalogLoading && catalog === null && (
        <p className={styles.helper}>{t('gateway.privacy.loading')}</p>
      )}

      {catalogError && (
        <Alert
          type="error"
          showIcon
          title={t('gateway.privacy.model.catalogFailed', { error: catalogError })}
          action={(
            <Button size="small" disabled={disabled} onClick={() => { void refreshCatalog(); }}>
              {t('gateway.privacy.retry')}
            </Button>
          )}
        />
      )}

      {catalog && catalog.errors.length > 0 && (
        <Alert
          type="warning"
          showIcon
          title={t('gateway.privacy.model.catalogErrors', { errors: catalog.errors.join('; ') })}
        />
      )}

      {selectedUnavailable && (
        <Alert
          type="error"
          showIcon
          title={t('gateway.privacy.model.selectedUnavailable')}
        />
      )}

      {builtinSelected && (
        statusLoading
          ? <p className={styles.helper}>{t('gateway.privacy.loading')}</p>
          : (
            <>
              {statusError && (
                <Alert
                  type="error"
                  showIcon
                  title={t('gateway.privacy.model.statusFailed', { error: statusError })}
                  action={(
                    <Button size="small" disabled={disabled} onClick={() => { void retryStatus(); }}>
                      {t('gateway.privacy.retry')}
                    </Button>
                  )}
                />
              )}
              {status && (
                <div className={styles.sectionDivider}>
                  <div className={styles.modelNameRow}>
                    <span className={styles.modelNameValue}>
                      {t('gateway.privacy.model.astrlinkName')}
                    </span>
                    <Tag>{t('gateway.privacy.model.builtin')}</Tag>
                    {renderStatusTag(status.state)}
                  </div>
                  {status.state === 'downloading' && (
                    <p className={styles.helper}>{t('gateway.privacy.model.downloadingHint')}</p>
                  )}
                  {status.state === 'ready' && (
                    <p className={styles.helper}>{t('gateway.privacy.model.readyHint')}</p>
                  )}
                  {status.state === 'error' && status.error && !downloadError && (
                    <Alert
                      type="error"
                      showIcon
                      title={t('gateway.privacy.model.downloadFailed', { error: status.error })}
                    />
                  )}
                  {isDownloading && (
                    <div className={styles.modelProgress}>
                      <Progress percent={percent} size="small" showInfo={false} />
                      <span className={styles.modelBytes}>
                        {t('gateway.privacy.model.bytes', {
                          done: formatMegabytes(status.downloadedBytes),
                          total: formatMegabytes(status.totalBytes),
                        })}
                      </span>
                    </div>
                  )}
                  {!isDownloading && (
                    status.state === 'absent'
                    || status.state === 'error'
                    || (status.state === 'runtime_missing' && status.runtimeDownloadSupported)
                  ) && (
                    <Button
                      className={styles.actionButton}
                      icon={<Download size={14} aria-hidden="true" />}
                      disabled={disabled || downloading}
                      onClick={() => { void download(); }}
                    >
                      {status.state === 'error'
                        ? t('gateway.privacy.model.retry')
                        : status.state === 'runtime_missing'
                          ? t('gateway.privacy.model.downloadRuntime')
                          : t('gateway.privacy.model.download')}
                    </Button>
                  )}
                  {status.state === 'runtime_missing' && (
                    <Alert
                      type="warning"
                      showIcon
                      title={t(status.runtimeDownloadSupported
                        ? 'gateway.privacy.model.runtimeUnavailable'
                        : 'gateway.privacy.model.runtimeManualRequired')}
                    />
                  )}
                  {status.state === 'ready' && !status.runtimeAvailable && (
                    <Alert type="warning" showIcon title={t('gateway.privacy.model.runtimeUnavailable')} />
                  )}
                  {model.enabled && status.state !== 'ready' && !isDownloading && (
                    <Alert type="warning" showIcon title={t('gateway.privacy.model.notReady')} />
                  )}
                </div>
              )}
            </>
          )
      )}

      {selectedEntry && selectedEntry.source === 'plugin' && (
        <div className={styles.sectionDivider}>
          <div className={styles.modelNameRow}>
            <span className={styles.modelNameValue}>{selectedEntry.name}</span>
            <Tag color="blue">
              {t('gateway.privacy.model.pluginSource', {
                name: selectedEntry.pluginName ?? selectedEntry.pluginId ?? '',
              })}
            </Tag>
            {renderModelStateTag(selectedEntry)}
          </div>
          {selectedEntry.path && (
            <div className={styles.modelPathRow}>
              <span className={styles.modelNameLabel}>{t('gateway.privacy.model.weightsPath')}</span>
              <Typography.Text
                className={styles.modelPath}
                ellipsis={{ tooltip: selectedEntry.path }}
              >
                {selectedEntry.path}
              </Typography.Text>
            </div>
          )}
          {!selectedEntry.runtimeAvailable && (
            <Alert type="info" showIcon title={t('gateway.privacy.model.pluginNotWired')} />
          )}
          {selectedEntry.state === 'error' && (
            <Alert
              type="error"
              showIcon
              title={t('gateway.privacy.model.weightsMissing')}
              description={selectedEntry.error ?? undefined}
            />
          )}
        </div>
      )}

      {downloadError && (
        <Alert
          type="error"
          showIcon
          title={t('gateway.privacy.model.downloadFailed', { error: downloadError })}
        />
      )}

      <div className={`${styles.modelScoreHeader} ${styles.sectionDivider}`}>
        <span id="privacy-model-threshold">{t('gateway.privacy.model.threshold')}</span>
        <span className={styles.modelScoreValue}>{score.toFixed(2)}</span>
      </div>
      <Slider
        min={0.5}
        max={1}
        step={0.05}
        value={score}
        // A plugin model's declared default arrives with the catalog; do not
        // let a fast drag persist the built-in 0.8 fallback before then.
        disabled={disabled || (catalogLoading && catalog === null)}
        aria-label={t('gateway.privacy.model.threshold')}
        onChange={(value) => onScoreChange(selectedId, value)}
      />
      <p className={styles.helper}>{t('gateway.privacy.model.thresholdHint')}</p>
      <p className={styles.helper}>{t('gateway.privacy.model.previewHint')}</p>
    </div>
  );
};

export default GatewayPrivacyModelSection;
