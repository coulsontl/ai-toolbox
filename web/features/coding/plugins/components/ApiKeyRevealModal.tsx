import React from 'react';
import { App, Modal, Spin } from 'antd';
import { Copy } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useRuntimeStore } from '@/stores/runtimeStore';
import InlineNotice from '@/components/common/InlineNotice';
import {
  getPluginModelRouterSettings,
  type PluginModelRouterSettings,
} from '@/services';
import { copyTextToClipboard } from '@/services/clipboardApi';
import { deriveLanModelRouterEndpoints } from '../utils/apiKeyHelpers';
import { deriveModelRouterEndpoints } from '../utils/modelRouteHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import modalStyles from './PluginModals.module.less';
import styles from './ApiKeyModals.module.less';

interface ApiKeyRevealModalProps {
  open: boolean;
  /** Full plaintext key fetched from the backend. */
  secretKey: string;
  apiKeyName: string;
  mode: 'view' | 'created' | 'rotated';
  /** Whether the gateway currently accepts non-local connections. */
  allowRemote?: boolean;
  /** LAN addresses reported by the backend; empty while remote access is off. */
  lanAddresses?: string[];
  /** Gateway listen port used to build the LAN endpoints. */
  gatewayListenPort?: number;
  onClose: () => void;
}

const ApiKeyRevealModal: React.FC<ApiKeyRevealModalProps> = ({
  open,
  secretKey,
  apiKeyName,
  mode,
  allowRemote = false,
  lanAddresses = [],
  gatewayListenPort = 0,
  onClose,
}) => {
  const { t } = useTranslation();
  const publicUrl = useRuntimeStore((state) => state.capabilities.publicUrl);
  const { message } = App.useApp();

  const [settings, setSettings] = React.useState<PluginModelRouterSettings | null>(null);
  const [endpointsLoading, setEndpointsLoading] = React.useState(false);
  const [endpointsError, setEndpointsError] = React.useState<string | null>(null);

  const loadEndpoints = React.useCallback(async () => {
    setEndpointsLoading(true);
    setEndpointsError(null);
    try {
      setSettings(await getPluginModelRouterSettings());
    } catch (error) {
      setEndpointsError(formatPluginError(error));
    } finally {
      setEndpointsLoading(false);
    }
  }, []);

  React.useEffect(() => {
    if (open) {
      void loadEndpoints();
    }
  }, [loadEndpoints, open]);

  const endpoints = React.useMemo(
    () => deriveModelRouterEndpoints(settings?.endpointUrl, publicUrl),
    [settings?.endpointUrl, publicUrl],
  );

  const lanEndpoints = React.useMemo(
    () => (allowRemote ? deriveLanModelRouterEndpoints(lanAddresses, gatewayListenPort) : []),
    [allowRemote, gatewayListenPort, lanAddresses],
  );

  const copyValue = async (value: string, successText: string) => {
    try {
      await copyTextToClipboard(value);
      message.success(successText);
    } catch (error) {
      message.error(t('plugins.apiKeys.copyFailed', { error: formatPluginError(error) }));
    }
  };

  const title = mode === 'created'
    ? t('plugins.apiKeys.reveal.titleCreated')
    : mode === 'rotated'
      ? t('plugins.apiKeys.reveal.titleRotated')
      : t('plugins.apiKeys.reveal.titleView', { name: apiKeyName });

  const renderEndpointRow = (label: string, endpointUrl: string) => (
    <div className={styles.endpointRow} key={label}>
      <span className={styles.endpointLabel}>{label}</span>
      <code className={styles.endpointValue}>{endpointUrl}</code>
      <button
        type="button"
        className={styles.rowIconButton}
        title={t('plugins.apiKeys.reveal.copyEndpoint', { label })}
        aria-label={t('plugins.apiKeys.reveal.copyEndpoint', { label })}
        onClick={() => void copyValue(endpointUrl, t('plugins.apiKeys.copySuccess'))}
      >
        <Copy size={13} aria-hidden="true" />
      </button>
    </div>
  );

  return (
    <Modal
      open={open}
      title={title}
      width={640}
      footer={null}
      onCancel={onClose}
      rootClassName={styles.modalRoot}
    >
      <div className={modalStyles.content}>
        {mode === 'created' ? (
          <InlineNotice
            type="success"
            title={t('plugins.apiKeys.reveal.createdNotice')}
          />
        ) : null}
        {mode === 'rotated' ? (
          <InlineNotice
            type="warning"
            title={t('plugins.apiKeys.reveal.rotatedNotice')}
          />
        ) : null}

        <div className={modalStyles.sectionCard}>
          <div className={styles.sectionHeadingRow}>
            <h3 className={modalStyles.sectionTitle}>
              {t('plugins.apiKeys.reveal.keyLabel')}
            </h3>
            <button
              type="button"
              className={`${modalStyles.actionButton} ${modalStyles.actionButtonPrimary}`}
              onClick={() => void copyValue(secretKey, t('plugins.apiKeys.copySuccess'))}
            >
              <Copy size={14} aria-hidden="true" />
              <span>{t('plugins.apiKeys.reveal.copy')}</span>
            </button>
          </div>
          <code className={styles.secretValue}>{secretKey}</code>
          <span className={modalStyles.sectionHint}>
            {t('plugins.apiKeys.reveal.keyHint')}
          </span>
        </div>

        <div className={modalStyles.sectionCard}>
          <h3 className={modalStyles.sectionTitle}>
            {t('plugins.apiKeys.reveal.endpoints')}
          </h3>
          {endpointsLoading ? (
            <div className={modalStyles.pickerLoading}>
              <Spin size="small" />
              <span>{t('common.loading')}</span>
            </div>
          ) : null}
          {!endpointsLoading && endpointsError ? (
            <InlineNotice
              type="error"
              title={t('plugins.apiKeys.reveal.endpointLoadFailed', {
                error: endpointsError,
              })}
              action={(
                <button
                  type="button"
                  className={modalStyles.textButton}
                  onClick={() => void loadEndpoints()}
                >
                  {t('common.retry')}
                </button>
              )}
            />
          ) : null}
          {!endpointsLoading && !endpointsError ? (
            endpoints ? (
              <div className={styles.endpointList}>
                {renderEndpointRow(
                  t('plugins.apiKeys.reveal.endpointOpenAi'),
                  endpoints.openai,
                )}
                {renderEndpointRow(
                  t('plugins.apiKeys.reveal.endpointAnthropic'),
                  endpoints.anthropic,
                )}
                {renderEndpointRow(
                  t('plugins.apiKeys.reveal.endpointGemini'),
                  endpoints.gemini,
                )}
              </div>
            ) : (
              <div className={styles.inlineEmpty}>
                {t('plugins.apiKeys.reveal.endpointUnavailable')}
              </div>
            )
          ) : null}
          <span className={modalStyles.sectionHint}>
            {t('plugins.apiKeys.reveal.endpointHint')}
          </span>
        </div>

        {lanEndpoints.length > 0 ? (
          <div className={modalStyles.sectionCard}>
            <h3 className={modalStyles.sectionTitle}>
              {t('plugins.apiKeys.reveal.lanEndpoints')}
            </h3>
            {lanEndpoints.map((lanEndpoint) => (
              <div className={styles.lanEndpointGroup} key={lanEndpoint.address}>
                <span className={styles.lanAddressTitle}>{lanEndpoint.address}</span>
                <div className={styles.endpointList}>
                  {renderEndpointRow(
                    t('plugins.apiKeys.reveal.endpointOpenAi'),
                    lanEndpoint.openai,
                  )}
                  {renderEndpointRow(
                    t('plugins.apiKeys.reveal.endpointAnthropic'),
                    lanEndpoint.anthropic,
                  )}
                  {renderEndpointRow(
                    t('plugins.apiKeys.reveal.endpointGemini'),
                    lanEndpoint.gemini,
                  )}
                </div>
              </div>
            ))}
            <span className={modalStyles.sectionHint}>
              {t('plugins.apiKeys.reveal.lanEndpointHint')}
            </span>
          </div>
        ) : null}

        <div className={modalStyles.footerActions}>
          <button
            type="button"
            className={`${modalStyles.actionButton} ${modalStyles.actionButtonPrimary}`}
            onClick={onClose}
          >
            {t('plugins.apiKeys.reveal.done')}
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default ApiKeyRevealModal;
