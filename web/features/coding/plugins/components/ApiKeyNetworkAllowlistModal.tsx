import React from 'react';
import { Input, Modal } from '@/ui';
import { Save } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import {
  setPluginApiKeyNetworkAccess,
  type PluginApiKeyListResponse,
} from '@/services';
import {
  formatAllowedIpsInput,
  parseAllowedIpsInput,
} from '../utils/apiKeyHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import modalStyles from './PluginModals.module.less';
import styles from './ApiKeyModals.module.less';

interface ApiKeyNetworkAllowlistModalProps {
  open: boolean;
  /** Global source IP / CIDR allowlist currently stored by the backend. */
  allowedIps: string[];
  /** LAN addresses shown as a connection hint; empty when unknown. */
  lanAddresses: string[];
  onClose: () => void;
  onSaved: (response: PluginApiKeyListResponse) => void;
}

/**
 * Edits the global source allowlist applied to every non-local connection.
 * An empty list allows any LAN address; loopback is always exempt.
 */
const ApiKeyNetworkAllowlistModal: React.FC<ApiKeyNetworkAllowlistModalProps> = ({
  open,
  allowedIps,
  lanAddresses,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();

  const [allowedIpsText, setAllowedIpsText] = React.useState('');
  const [saving, setSaving] = React.useState(false);
  const [saveError, setSaveError] = React.useState<string | null>(null);

  React.useEffect(() => {
    if (!open) {
      return;
    }
    setAllowedIpsText(formatAllowedIpsInput(allowedIps));
    setSaving(false);
    setSaveError(null);
  }, [allowedIps, open]);

  const handleSave = async () => {
    setSaving(true);
    setSaveError(null);
    try {
      const response = await setPluginApiKeyNetworkAccess({
        allowedIps: parseAllowedIpsInput(allowedIpsText),
      });
      onSaved(response);
    } catch (error) {
      setSaveError(
        t('plugins.apiKeys.network.allowlistSaveFailed', {
          error: formatPluginError(error),
        }),
      );
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      open={open}
      title={t('plugins.apiKeys.network.allowlistTitle')}
      width={560}
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      rootClassName={styles.modalRoot}
    >
      <div className={modalStyles.content}>
        <InlineNotice
          type="info"
          title={t('plugins.apiKeys.network.allowlistIntro')}
          description={t('plugins.apiKeys.network.allowlistLoopbackHint')}
        />

        <div className={modalStyles.sectionCard}>
          <h3 className={modalStyles.sectionTitle}>
            {t('plugins.apiKeys.network.allowlistFieldTitle')}
          </h3>
          <Input.TextArea
            className={styles.textInput}
            value={allowedIpsText}
            autoSize={{ minRows: 4, maxRows: 8 }}
            placeholder={t('plugins.apiKeys.network.allowlistPlaceholder')}
            aria-label={t('plugins.apiKeys.network.allowlistFieldTitle')}
            onChange={(event) => setAllowedIpsText(event.target.value)}
          />
          <span className={modalStyles.sectionHint}>
            {t('plugins.apiKeys.network.allowlistFormatHint')}
          </span>
          {lanAddresses.length > 0 ? (
            <span className={modalStyles.sectionHint}>
              {t('plugins.apiKeys.network.allowlistLanHint', {
                addresses: lanAddresses.join(' · '),
              })}
            </span>
          ) : null}
        </div>

        {saveError ? <InlineNotice type="error" title={saveError} /> : null}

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
            disabled={saving}
            onClick={() => void handleSave()}
          >
            <Save size={15} aria-hidden="true" />
            <span>
              {saving
                ? t('plugins.apiKeys.network.allowlistSaving')
                : t('plugins.apiKeys.network.allowlistSave')}
            </span>
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default ApiKeyNetworkAllowlistModal;
