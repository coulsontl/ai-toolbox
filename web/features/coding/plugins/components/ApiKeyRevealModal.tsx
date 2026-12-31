import React from 'react';
import { App, Modal, Spin } from '@/ui';
import { Copy } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useRuntimeStore } from '@/stores/runtimeStore';
import InlineNotice from '@/components/common/InlineNotice';
import {
  getPluginModelRouterSettings,
  type PluginApiKeyAccessScope,
  type PluginModelRouterSettings,
} from '@/services';
import { copyTextToClipboard } from '@/services/clipboardApi';
import {
  deriveLanModelRouterEndpoints,
  derivePluginToolsMcpEndpoint,
} from '../utils/apiKeyHelpers';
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
  /** Channel access scope; legacy callers default to `all`. */
  channelScope?: PluginApiKeyAccessScope;
  /** MCP tool access scope; legacy callers default to `all`. */
  toolScope?: PluginApiKeyAccessScope;
  /** Selected MCP tool names shown next to the MCP endpoint. */
  allowedToolNames?: string[];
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
  channelScope = 'all',
  toolScope = 'all',
  allowedToolNames = [],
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

  const showModelEndpoints = channelScope !== 'none';
  const showToolEndpoints = toolScope !== 'none';
  const rootCompatEnabled = Boolean(settings?.rootCompatEnabled);

  const endpoints = React.useMemo(
    () => deriveModelRouterEndpoints(settings?.endpointUrl, publicUrl, rootCompatEnabled),
    [publicUrl, rootCompatEnabled, settings?.endpointUrl],
  );

  const mcpEndpoint = React.useMemo(
    () => derivePluginToolsMcpEndpoint(
      settings?.endpointUrl,
      publicUrl,
      gatewayListenPort,
      rootCompatEnabled,
    ),
    [gatewayListenPort, publicUrl, rootCompatEnabled, settings?.endpointUrl],
  );

  const lanEndpoints = React.useMemo(
    () => (allowRemote
      ? deriveLanModelRouterEndpoints(lanAddresses, gatewayListenPort, rootCompatEnabled)
      : []),
    [allowRemote, gatewayListenPort, lanAddresses, rootCompatEnabled],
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

  const renderRetryAction = () => (
    <button
      type="button"
      className={modalStyles.textButton}
      onClick={() => void loadEndpoints()}
    >
      {t('common.retry')}
    </button>
  );

  const renderToolEndpointBody = () => {
    if (endpointsLoading && !mcpEndpoint) {
      return (
        <div className={modalStyles.pickerLoading}>
          <Spin size="small" />
          <span>{t('common.loading')}</span>
        </div>
      );
    }
    if (mcpEndpoint) {
      return (
        <div className={styles.endpointList}>
          {renderEndpointRow(t('plugins.apiKeys.reveal.mcpEndpointLabel'), mcpEndpoint)}
        </div>
      );
    }
    if (endpointsError) {
      return (
        <InlineNotice
          type="error"
          title={t('plugins.apiKeys.reveal.endpointLoadFailed', {
            error: endpointsError,
          })}
          action={renderRetryAction()}
        />
      );
    }
    return (
      <div className={styles.inlineEmpty}>
        {t('plugins.apiKeys.reveal.mcpEndpointUnavailable')}
      </div>
    );
  };

  // Desktop `/mcp/plugins` is loopback-only (remote calls get 403), so the
  // LAN section only ever carries the model routing endpoints.
  const showLanSection = showModelEndpoints && lanEndpoints.length > 0;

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

        {showModelEndpoints || showToolEndpoints ? (
          <div className={modalStyles.sectionCard}>
            <h3 className={modalStyles.sectionTitle}>
              {t('plugins.apiKeys.reveal.endpoints')}
            </h3>
            {!showModelEndpoints && showToolEndpoints ? (
              <InlineNotice
                type="info"
                title={t('plugins.apiKeys.reveal.toolsOnlyNotice')}
              />
            ) : null}

            {showModelEndpoints ? (
              <div className={styles.endpointGroup}>
                <span className={styles.endpointGroupTitle}>
                  {t('plugins.apiKeys.reveal.modelEndpoints')}
                </span>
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
                    action={renderRetryAction()}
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
                {rootCompatEnabled ? (
                  <span className={modalStyles.sectionHint}>
                    {t('plugins.apiKeys.reveal.endpointHintRootCompat')}
                  </span>
                ) : null}
                <span className={modalStyles.sectionHint}>
                  {t('plugins.apiKeys.reveal.billingEndpointsHint')}
                </span>
              </div>
            ) : null}

            {showToolEndpoints ? (
              <div className={styles.endpointGroup}>
                <span className={styles.endpointGroupTitle}>
                  {t('plugins.apiKeys.reveal.mcpEndpoints')}
                </span>
                {renderToolEndpointBody()}
                <span className={modalStyles.sectionHint}>
                  {t('plugins.apiKeys.reveal.mcpEndpointHint')}
                </span>
                {rootCompatEnabled ? (
                  <span className={modalStyles.sectionHint}>
                    {t('plugins.apiKeys.reveal.mcpEndpointHintRootCompat')}
                  </span>
                ) : null}
                {toolScope === 'selected' && allowedToolNames.length > 0 ? (
                  <span className={modalStyles.sectionHint}>
                    {t('plugins.apiKeys.reveal.allowedToolsHint', {
                      tools: allowedToolNames.join(', '),
                    })}
                  </span>
                ) : null}
              </div>
            ) : null}
          </div>
        ) : (
          <InlineNotice
            type="info"
            title={t('plugins.apiKeys.reveal.noScopeNotice')}
          />
        )}

        {showLanSection ? (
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
            {rootCompatEnabled ? (
              <span className={modalStyles.sectionHint}>
                {t('plugins.apiKeys.reveal.endpointHintRootCompat')}
              </span>
            ) : null}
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
