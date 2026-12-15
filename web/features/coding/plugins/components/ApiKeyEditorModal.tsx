import React from 'react';
import { Input, Modal, Select } from 'antd';
import { Save } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import {
  createPluginApiKey,
  updatePluginApiKey,
  type PluginApiKeyView,
} from '@/services';
import {
  formatAllowedIpsInput,
  parseAllowedIpsInput,
} from '../utils/apiKeyHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import modalStyles from './PluginModals.module.less';
import styles from './ApiKeyModals.module.less';

/** One selectable allowed-channel entry in the editor. */
export interface ApiKeyChannelOption {
  id: string;
  name: string;
  source: 'plugin' | 'custom';
  enabled: boolean;
  tags?: string[];
}

export interface ApiKeyEditorSavedResult {
  item: PluginApiKeyView;
  /** Present after creation; the parent opens the reveal modal with it. */
  secretKey?: string;
}

interface ApiKeyEditorModalProps {
  open: boolean;
  /** `null` creates a new key; otherwise edits that record. */
  apiKey: PluginApiKeyView | null;
  channels: ApiKeyChannelOption[];
  onClose: () => void;
  onSaved: (result: ApiKeyEditorSavedResult) => void;
}

const ApiKeyEditorModal: React.FC<ApiKeyEditorModalProps> = ({
  open,
  apiKey,
  channels,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();

  const [name, setName] = React.useState('');
  const [remark, setRemark] = React.useState('');
  const [selectedChannels, setSelectedChannels] = React.useState<string[]>([]);
  const [allowedIpsText, setAllowedIpsText] = React.useState('');
  const [saving, setSaving] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);

  React.useEffect(() => {
    if (!open) {
      return;
    }
    setName(apiKey?.name ?? '');
    setRemark(apiKey?.remark ?? '');
    setSelectedChannels(apiKey?.allowedChannelIds ?? []);
    setAllowedIpsText(formatAllowedIpsInput(apiKey?.allowedIps ?? []));
    setSaving(false);
    setFormError(null);
  }, [apiKey, open]);

  const channelById = React.useMemo(
    () => new Map(channels.map((channel) => [channel.id, channel])),
    [channels],
  );

  const groupedOptions = React.useMemo(() => {
    const knownIds = new Set(channels.map((channel) => channel.id));
    const pluginOptions = channels
      .filter((channel) => channel.source === 'plugin')
      .map((channel) => ({
        value: channel.id,
        label: channel.name,
      }));
    const customOptions = channels
      .filter((channel) => channel.source === 'custom')
      .map((channel) => ({
        value: channel.id,
        label: channel.enabled
          ? channel.name
          : `${channel.name}${t('plugins.apiKeys.editor.channelDisabledSuffix')}`,
      }));
    // A key can still reference a channel that was deleted after it was
    // created; keep the id selectable so the reader can see and remove it.
    const missingOptions = selectedChannels
      .filter((id) => !knownIds.has(id))
      .map((id) => ({
        value: id,
        label: t('plugins.apiKeys.editor.channelUnavailable', { id }),
      }));

    const groups: Array<{ label: string; options: Array<{ value: string; label: string }> }> = [];
    if (pluginOptions.length > 0) {
      groups.push({
        label: t('plugins.apiKeys.editor.channelGroupPlugin'),
        options: pluginOptions,
      });
    }
    if (customOptions.length > 0) {
      groups.push({
        label: t('plugins.apiKeys.editor.channelGroupCustom'),
        options: customOptions,
      });
    }
    if (missingOptions.length > 0) {
      groups.push({
        label: t('plugins.apiKeys.editor.channelGroupMissing'),
        options: missingOptions,
      });
    }
    return groups;
  }, [channels, selectedChannels, t]);

  const handleSave = async () => {
    const trimmedName = name.trim();
    if (!trimmedName) {
      setFormError(t('plugins.apiKeys.editor.nameRequired'));
      return;
    }
    setSaving(true);
    setFormError(null);
    try {
      const allowedIps = parseAllowedIpsInput(allowedIpsText);
      if (apiKey) {
        const item = await updatePluginApiKey({
          id: apiKey.id,
          name: trimmedName,
          remark: remark.trim(),
          allowedChannelIds: selectedChannels,
          allowedIps,
        });
        onSaved({ item });
      } else {
        const created = await createPluginApiKey({
          name: trimmedName,
          remark: remark.trim(),
          allowedChannelIds: selectedChannels,
          allowedIps,
        });
        onSaved({ item: created.item, secretKey: created.secretKey });
      }
    } catch (error) {
      setFormError(
        t('plugins.apiKeys.editor.saveFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      open={open}
      title={apiKey
        ? t('plugins.apiKeys.editor.editTitle')
        : t('plugins.apiKeys.editor.createTitle')}
      width={560}
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      rootClassName={styles.modalRoot}
    >
      <div className={modalStyles.content}>
        <div className={modalStyles.sectionCard}>
          <div className={modalStyles.formFieldRow}>
            <span className={modalStyles.formLabel}>{t('plugins.apiKeys.editor.name')}</span>
            <div className={modalStyles.formControl}>
              <Input
                className={styles.textInput}
                value={name}
                maxLength={80}
                placeholder={t('plugins.apiKeys.editor.namePlaceholder')}
                aria-label={t('plugins.apiKeys.editor.name')}
                onChange={(event) => setName(event.target.value)}
              />
            </div>
          </div>

          <div className={modalStyles.formFieldRow}>
            <span className={modalStyles.formLabel}>{t('plugins.apiKeys.editor.remark')}</span>
            <div className={modalStyles.formControl}>
              <Input
                className={styles.textInput}
                value={remark}
                maxLength={200}
                placeholder={t('plugins.apiKeys.editor.remarkPlaceholder')}
                aria-label={t('plugins.apiKeys.editor.remark')}
                onChange={(event) => setRemark(event.target.value)}
              />
            </div>
          </div>

          <div className={modalStyles.formFieldRow}>
            <span className={modalStyles.formLabel}>{t('plugins.apiKeys.editor.channels')}</span>
            <div className={styles.formControlStack}>
              <Select
                mode="multiple"
                allowClear
                className={styles.selectWide}
                value={selectedChannels}
                options={groupedOptions}
                showSearch={{
                  filterOption: (inputValue, option) => {
                    const needle = inputValue.trim().toLowerCase();
                    if (!needle) {
                      return true;
                    }
                    const optionRecord = option as {
                      value?: string | number;
                      label?: React.ReactNode;
                    } | undefined;
                    const channel = channelById.get(String(optionRecord?.value ?? ''));
                    const label = typeof optionRecord?.label === 'string'
                      ? optionRecord.label
                      : '';
                    const tags = channel?.tags ?? [];
                    return [label, ...tags].join(' ').toLowerCase().includes(needle);
                  },
                }}
                placeholder={t('plugins.apiKeys.editor.channelsPlaceholder')}
                onChange={setSelectedChannels}
              />
              <span className={modalStyles.sectionHint}>
                {t('plugins.apiKeys.editor.channelsHint')}
              </span>
            </div>
          </div>

          <div className={modalStyles.formFieldRow}>
            <span className={modalStyles.formLabel}>
              {t('plugins.apiKeys.editor.allowedIps')}
            </span>
            <div className={styles.formControlStack}>
              <Input.TextArea
                className={styles.textInput}
                value={allowedIpsText}
                autoSize={{ minRows: 2, maxRows: 3 }}
                placeholder={t('plugins.apiKeys.editor.allowedIpsPlaceholder')}
                aria-label={t('plugins.apiKeys.editor.allowedIps')}
                onChange={(event) => setAllowedIpsText(event.target.value)}
              />
              <span className={modalStyles.sectionHint}>
                {t('plugins.apiKeys.editor.allowedIpsHint')}
              </span>
            </div>
          </div>
        </div>

        {formError ? <InlineNotice type="error" title={formError} /> : null}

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
                ? t('plugins.apiKeys.editor.saving')
                : t('plugins.apiKeys.editor.save')}
            </span>
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default ApiKeyEditorModal;
