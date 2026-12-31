import React from 'react';
import { App, InputNumber, Modal, Select, Spin } from '@/ui';
import { ArrowRight, Copy, Save } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useNavigate } from 'react-router-dom';
import { useRuntimeStore } from '@/stores/runtimeStore';
import { AppSwitch } from '@/components/common/AppSwitch';
import FieldHelp from '@/components/common/FieldHelp';
import {
  getPluginModelRouterSettings,
  getProxyGatewaySettings,
  savePluginModelRouterSettings,
  type ModelRouterDefaultLoadBalancerStrategy,
  type ModelRouterDefaultStickyMode,
  type PluginModelRouterSettings,
  type ProxyGatewaySettings,
} from '@/services';
import { copyTextToClipboard } from '@/services/clipboardApi';
import { setRootCompatEnabled as syncRootCompatEnabledCache } from '@/features/coding/shared/gateway/rootCompatState';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  deriveModelRouterEndpoints,
  formatModelRouterRetrySummary,
} from '../utils/modelRouteHelpers';
import modalStyles from './PluginModals.module.less';
import styles from './ModelRouterModals.module.less';

interface ModelRouterSettingsModalProps {
  open: boolean;
  /** Last settings the routes view loaded; the modal re-reads when absent. */
  settings: PluginModelRouterSettings | null;
  onClose: () => void;
  onSaved: (settings: PluginModelRouterSettings) => void;
}

const TTL_QUICK_VALUES = [900, 1800, 3600];

const ModelRouterSettingsModal: React.FC<ModelRouterSettingsModalProps> = ({
  open,
  settings,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const publicUrl = useRuntimeStore((state) => state.capabilities.publicUrl);
  const { message } = App.useApp();

  const initializedRef = React.useRef(false);
  const [current, setCurrent] = React.useState<PluginModelRouterSettings | null>(settings);
  const [gatewaySettings, setGatewaySettings] = React.useState<ProxyGatewaySettings | null>(null);
  const [loading, setLoading] = React.useState(false);
  const [loadError, setLoadError] = React.useState<string | null>(null);
  const [strategy, setStrategy] = React.useState<ModelRouterDefaultLoadBalancerStrategy>('adaptive');
  const [stickyMode, setStickyMode] = React.useState<ModelRouterDefaultStickyMode>(
    'prefer_previous_channel',
  );
  const [stickyTtlSecs, setStickyTtlSecs] = React.useState(1800);
  const [rootCompatEnabled, setRootCompatEnabled] = React.useState(false);
  const [saving, setSaving] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);

  const applySettings = (next: PluginModelRouterSettings) => {
    setCurrent(next);
    setStrategy(next.loadBalancerStrategy);
    setStickyMode(next.stickyMode);
    setStickyTtlSecs(next.stickyTtlSecs);
    setRootCompatEnabled(Boolean(next.rootCompatEnabled));
  };

  React.useEffect(() => {
    if (!open) {
      initializedRef.current = false;
      return;
    }
    if (initializedRef.current) {
      return;
    }
    initializedRef.current = true;
    setFormError(null);
    setSaving(false);
    if (settings) {
      setLoadError(null);
      applySettings(settings);
      return;
    }

    let disposed = false;
    setLoading(true);
    getPluginModelRouterSettings()
      .then((next) => {
        if (!disposed) {
          setLoadError(null);
          applySettings(next);
          syncRootCompatEnabledCache(Boolean(next.rootCompatEnabled));
        }
      })
      .catch((error) => {
        if (!disposed) {
          setLoadError(formatPluginError(error));
        }
      })
      .finally(() => {
        if (!disposed) {
          setLoading(false);
        }
      });
    return () => {
      disposed = true;
    };
  }, [open, settings]);

  // Read-only reference values from the gateway; a failure falls back silently
  // to the "follows gateway settings" hint and never blocks this form.
  React.useEffect(() => {
    if (!open) {
      setGatewaySettings(null);
      return;
    }
    let disposed = false;
    getProxyGatewaySettings()
      .then((next) => {
        if (!disposed) {
          setGatewaySettings(next);
        }
      })
      .catch(() => {
        if (!disposed) {
          setGatewaySettings(null);
        }
      });
    return () => {
      disposed = true;
    };
  }, [open]);

  const strategyOptions = React.useMemo<Array<{
    value: ModelRouterDefaultLoadBalancerStrategy;
    label: string;
  }>>(() => [
    { value: 'adaptive', label: t('plugins.routes.strategy.adaptive') },
    { value: 'weighted_round_robin', label: t('plugins.routes.strategy.weightedRoundRobin') },
    { value: 'failover', label: t('plugins.routes.strategy.failover') },
  ], [t]);

  const stickyOptions = React.useMemo<Array<{
    value: ModelRouterDefaultStickyMode;
    label: string;
  }>>(() => [
    {
      value: 'prefer_previous_channel',
      label: t('plugins.routes.sticky.preferPreviousChannelOption'),
    },
    {
      value: 'prefer_previous_within_priority',
      label: t('plugins.routes.sticky.preferPreviousWithinPriorityOption'),
    },
    { value: 'disabled', label: t('plugins.routes.sticky.disabled') },
  ], [t]);

  const endpoints = React.useMemo(
    () => deriveModelRouterEndpoints(current?.endpointUrl, publicUrl, rootCompatEnabled),
    [current?.endpointUrl, publicUrl, rootCompatEnabled],
  );

  const handleCopyEndpoint = async (endpointUrl: string) => {
    try {
      await copyTextToClipboard(endpointUrl);
      message.success(t('plugins.routes.copySuccess'));
    } catch (error) {
      message.error(t('plugins.routes.copyFailed', { error: formatPluginError(error) }));
    }
  };

  const renderEndpointRow = (label: string, endpointUrl: string) => {
    const copyLabel = t('plugins.routes.settings.copyEndpointLabel', { label });
    return (
      <div className={styles.endpointRow}>
        <span className={styles.endpointLabel}>{label}</span>
        <code className={styles.endpointValue}>{endpointUrl}</code>
        <button
          type="button"
          className={modalStyles.iconButton}
          title={copyLabel}
          aria-label={copyLabel}
          onClick={() => void handleCopyEndpoint(endpointUrl)}
        >
          <Copy size={14} aria-hidden="true" />
        </button>
      </div>
    );
  };

  const handleSave = async () => {
    if (!Number.isFinite(stickyTtlSecs) || stickyTtlSecs < 60 || stickyTtlSecs > 86400) {
      setFormError(t('plugins.routes.settings.ttlRange'));
      return;
    }
    setSaving(true);
    setFormError(null);
    try {
      const saved = await savePluginModelRouterSettings({
        loadBalancerStrategy: strategy,
        stickyMode,
        stickyTtlSecs,
        rootCompatEnabled,
      });
      syncRootCompatEnabledCache(Boolean(saved.rootCompatEnabled));
      message.success(t('plugins.routes.settings.saveSuccess'));
      onSaved(saved);
    } catch (error) {
      setFormError(
        t('plugins.routes.settings.saveFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setSaving(false);
    }
  };

  const gatewayRunning = Boolean(current?.gatewayRunning);

  return (
    <Modal
      open={open}
      title={t('plugins.routes.settings.title')}
      width={760}
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      rootClassName={styles.modalRoot}
    >
      <div className={modalStyles.content}>
        {loading ? (
          <div className={modalStyles.pickerLoading}>
            <Spin size="small" />
            <span>{t('common.loading')}</span>
          </div>
        ) : null}

        {loadError ? (
          <div className={modalStyles.pickerError}>
            {t('plugins.routes.settings.loadFailed', { error: loadError })}
          </div>
        ) : null}

        <div className={styles.endpointBlock}>
          <div className={styles.endpointBlockHeader}>
            <span className={modalStyles.formLabel}>
              {t('plugins.routes.settings.endpoints')}
            </span>
            <span
              className={`${styles.gatewayBadge} ${
                gatewayRunning ? styles.gatewayRunning : styles.gatewayStopped
              }`}
            >
              {!current
                ? t('plugins.routes.gatewayUnknown')
                : gatewayRunning
                  ? t('plugins.routes.gatewayRunning')
                  : t('plugins.routes.gatewayStopped')}
            </span>
          </div>
          <div className={styles.rootCompatRow}>
            <span className={styles.rootCompatLabel}>
              {t('plugins.routes.settings.rootCompat')}
              <FieldHelp text={t('plugins.routes.settings.rootCompatHelp')} />
            </span>
            <AppSwitch
              size="sm"
              checked={rootCompatEnabled}
              disabled={!current || loading || Boolean(loadError)}
              ariaLabel={t('plugins.routes.settings.rootCompat')}
              onChange={setRootCompatEnabled}
            />
          </div>
          {endpoints ? (
            <div className={styles.endpointList}>
              {renderEndpointRow(
                t('plugins.routes.settings.endpointOpenAi'),
                endpoints.openai,
              )}
              {renderEndpointRow(
                t('plugins.routes.settings.endpointAnthropic'),
                endpoints.anthropic,
              )}
              {renderEndpointRow(
                t('plugins.routes.settings.endpointGemini'),
                endpoints.gemini,
              )}
            </div>
          ) : (
            <code className={styles.endpointValue}>
              {t('plugins.routes.endpointUnavailable')}
            </code>
          )}
          <span className={modalStyles.sectionHint}>
            {rootCompatEnabled
              ? t('plugins.routes.settings.endpointHintRootCompat')
              : t('plugins.routes.settings.endpointHint')}
          </span>
        </div>

        <div className={styles.formFieldRow}>
          <span className={modalStyles.formLabel}>
            {t('plugins.routes.settings.strategy')}
            <FieldHelp text={t('plugins.routes.settings.strategyHelp')} />
          </span>
          <div className={modalStyles.formControl}>
            <Select<ModelRouterDefaultLoadBalancerStrategy>
              className={styles.selectWide}
              value={strategy}
              options={strategyOptions}
              onChange={setStrategy}
            />
          </div>
        </div>

        <div className={styles.formFieldRow}>
          <span className={modalStyles.formLabel}>
            {t('plugins.routes.settings.sticky')}
            <FieldHelp text={t('plugins.routes.settings.stickyHelp')} />
          </span>
          <div className={modalStyles.formControl}>
            <Select<ModelRouterDefaultStickyMode>
              className={styles.selectWide}
              popupMatchSelectWidth={false}
              value={stickyMode}
              options={stickyOptions}
              onChange={setStickyMode}
            />
          </div>
        </div>

        <div className={styles.formFieldRow}>
          <span className={modalStyles.formLabel}>
            {t('plugins.routes.settings.ttl')}
            <FieldHelp text={t('plugins.routes.settings.ttlHelp')} />
          </span>
          <div className={modalStyles.formControl}>
            <InputNumber
              min={60}
              max={86400}
              step={60}
              precision={0}
              value={stickyTtlSecs}
              aria-label={t('plugins.routes.settings.ttl')}
              onChange={(value) => setStickyTtlSecs(
                typeof value === 'number' ? value : 60,
              )}
              style={{ width: 132 }}
            />
            <span className={modalStyles.sectionHint}>
              {t('plugins.routes.settings.ttlUnit')}
            </span>
            <div className={styles.quickTtl}>
              {TTL_QUICK_VALUES.map((value) => (
                <button
                  key={value}
                  type="button"
                  className={modalStyles.textButton}
                  onClick={() => setStickyTtlSecs(value)}
                >
                  {value === 900
                    ? t('plugins.routes.settings.quick15')
                    : value === 1800
                      ? t('plugins.routes.settings.quick30')
                      : t('plugins.routes.settings.quick60')}
                </button>
              ))}
            </div>
          </div>
        </div>

        <div className={`${styles.formFieldRow} ${styles.formFieldRowTop}`}>
          <span className={modalStyles.formLabel}>
            {t('plugins.routes.settings.retryPolicy')}
            <FieldHelp text={t('plugins.routes.settings.retryPolicyHelp')} />
          </span>
          <div className={modalStyles.formControl}>
            <div className={styles.retryReference}>
              <span className={styles.retrySummary}>
                {gatewaySettings
                  ? formatModelRouterRetrySummary(gatewaySettings, t)
                  : t('plugins.routes.settings.retryFallback')}
              </span>
              <button
                type="button"
                className={`${modalStyles.actionButton} ${modalStyles.actionButtonPrimary}`}
                onClick={() => {
                  onClose();
                  navigate('/gateway/settings');
                }}
              >
                <span>{t('plugins.routes.settings.openGatewaySettings')}</span>
                <ArrowRight size={13} aria-hidden="true" />
              </button>
            </div>
          </div>
        </div>

        {formError ? <div className={modalStyles.formError}>{formError}</div> : null}
        <div className={modalStyles.footerActions}>
          <button
            type="button"
            className={modalStyles.actionButton}
            disabled={saving}
            onClick={onClose}
          >
            {t('common.cancel')}
          </button>
          <button
            type="button"
            className={`${modalStyles.actionButton} ${modalStyles.actionButtonPrimary}`}
            disabled={saving || loading || Boolean(loadError) || !current}
            onClick={() => void handleSave()}
          >
            <Save size={15} aria-hidden="true" />
            <span>
              {saving
                ? t('plugins.routes.settings.saving')
                : t('plugins.routes.settings.save')}
            </span>
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default ModelRouterSettingsModal;