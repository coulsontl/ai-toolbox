import React from 'react';
import { Modal } from 'antd';
import { Save } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  updateCustomChannel,
  type CustomChannelModel,
  type CustomChannelView,
} from '@/services';
import { normalizeCustomChannelModel } from '../utils/customChannelHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import ChannelModelsEditor from './ChannelModelsEditor';
import styles from './CustomChannelModals.module.less';

interface CustomChannelModelsModalProps {
  open: boolean;
  channel: CustomChannelView | null;
  onClose: () => void;
  onSaved: (channel: CustomChannelView) => void;
}

/** Quick model management for an existing custom channel. */
const CustomChannelModelsModal: React.FC<CustomChannelModelsModalProps> = ({
  open,
  channel,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();

  const lastInitRef = React.useRef<string | null>(null);
  const [models, setModels] = React.useState<CustomChannelModel[]>([]);
  const [saving, setSaving] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);

  React.useEffect(() => {
    if (!open) {
      lastInitRef.current = null;
      return;
    }
    if (!channel || lastInitRef.current === channel.id) {
      return;
    }
    lastInitRef.current = channel.id;
    setModels(channel.models);
    setSaving(false);
    setFormError(null);
  }, [channel, open]);

  const handleSave = async () => {
    if (!channel) {
      return;
    }
    const cleanModels: CustomChannelModel[] = [];
    const seenModelIds = new Set<string>();
    for (const model of models) {
      const normalized = normalizeCustomChannelModel(model);
      if (!normalized.id || seenModelIds.has(normalized.id)) {
        continue;
      }
      seenModelIds.add(normalized.id);
      cleanModels.push(normalized);
    }

    setSaving(true);
    setFormError(null);
    try {
      const saved = await updateCustomChannel({ id: channel.id, models: cleanModels });
      onSaved(saved);
    } catch (error) {
      setFormError(
        t('plugins.accounts.custom.modelsModal.saveFailed', {
          error: formatPluginError(error),
        }),
      );
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      open={open && Boolean(channel)}
      title={channel
        ? t('plugins.accounts.custom.modelsModal.title', { name: channel.name })
        : ''}
      width="min(980px, 92vw)"
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        <div className={styles.sectionCard}>
          {channel ? (
            <ChannelModelsEditor
              channelId={channel.id}
              protocol={channel.protocol}
              baseUrl={channel.baseUrl}
              apiKey=""
              models={models}
              onChange={setModels}
            />
          ) : null}
        </div>

        {formError ? <div className={styles.formError}>{formError}</div> : null}

        <div className={styles.footerActions}>
          <button
            type="button"
            className={styles.actionButton}
            disabled={saving}
            onClick={onClose}
          >
            {t('common.cancel')}
          </button>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            disabled={saving || !channel}
            onClick={() => void handleSave()}
          >
            <Save size={15} aria-hidden="true" />
            <span>
              {saving
                ? t('plugins.accounts.custom.modelsModal.saving')
                : t('plugins.accounts.custom.modelsModal.save')}
            </span>
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default CustomChannelModelsModal;
