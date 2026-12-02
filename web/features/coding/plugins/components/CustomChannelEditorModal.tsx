import React from 'react';
import { Input, Modal, Select, Switch } from 'antd';
import { Save } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  createCustomChannel,
  updateCustomChannel,
  type ChannelScheduleStrategy,
  type CustomChannelModel,
  type CustomChannelProtocol,
  type CustomChannelView,
} from '@/services';
import {
  CHANNEL_SCHEDULE_STRATEGIES,
  CUSTOM_CHANNEL_PRESETS,
  customChannelKeyStrategyLabel,
  normalizeCustomChannelModel,
  parseCustomChannelApiKeys,
} from '../utils/customChannelHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import ChannelModelsEditor from './ChannelModelsEditor';
import styles from './CustomChannelModals.module.less';

interface CustomChannelEditorModalProps {
  open: boolean;
  /** `null` creates a new channel; a row edits it. */
  channel: CustomChannelView | null;
  onClose: () => void;
  onSaved: (channel: CustomChannelView) => void;
}

const CustomChannelEditorModal: React.FC<CustomChannelEditorModalProps> = ({
  open,
  channel,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();

  const lastInitRef = React.useRef<string | null>(null);
  const [name, setName] = React.useState('');
  const [protocol, setProtocol] = React.useState<CustomChannelProtocol>('openai-chat');
  const [baseUrl, setBaseUrl] = React.useState('');
  const [apiKey, setApiKey] = React.useState('');
  const [keyStrategy, setKeyStrategy] = React.useState<ChannelScheduleStrategy>('round_robin');
  const [enabled, setEnabled] = React.useState(true);
  const [remark, setRemark] = React.useState('');
  const [models, setModels] = React.useState<CustomChannelModel[]>([]);
  const [saving, setSaving] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);

  React.useEffect(() => {
    if (!open) {
      lastInitRef.current = null;
      return;
    }
    const initKey = channel?.id ?? 'new-channel';
    if (lastInitRef.current === initKey) {
      return;
    }
    lastInitRef.current = initKey;
    setName(channel?.name ?? '');
    setProtocol(channel?.protocol ?? 'openai-chat');
    setBaseUrl(channel?.baseUrl ?? '');
    setApiKey((channel?.apiKeys ?? []).join('\n'));
    setKeyStrategy(channel?.keyStrategy ?? 'round_robin');
    setEnabled(channel?.enabled ?? true);
    setRemark(channel?.remark ?? '');
    setModels(channel?.models ?? []);
    setSaving(false);
    setFormError(null);
  }, [channel, open]);

  const protocolOptions = React.useMemo<Array<{
    value: CustomChannelProtocol;
    label: string;
  }>>(() => [
    { value: 'openai-chat', label: t('plugins.accounts.custom.protocol.openaiChat') },
    { value: 'openai-responses', label: t('plugins.accounts.custom.protocol.openaiResponses') },
    { value: 'anthropic', label: t('plugins.accounts.custom.protocol.anthropic') },
    { value: 'gemini', label: t('plugins.accounts.custom.protocol.gemini') },
  ], [t]);

  const keyStrategyOptions = React.useMemo<Array<{
    value: ChannelScheduleStrategy;
    label: string;
  }>>(() => CHANNEL_SCHEDULE_STRATEGIES.map((value) => ({
    value,
    label: customChannelKeyStrategyLabel(t, value),
  })), [t]);

  const applyPreset = (presetId: string) => {
    const preset = CUSTOM_CHANNEL_PRESETS.find((entry) => entry.id === presetId);
    if (!preset) {
      return;
    }
    setProtocol(preset.protocol);
    setBaseUrl(preset.baseUrl);
  };

  const handleSave = async () => {
    const trimmedName = name.trim();
    const trimmedBaseUrl = baseUrl.trim();
    if (!trimmedName) {
      setFormError(t('plugins.accounts.custom.editor.nameRequired'));
      return;
    }
    if (!trimmedBaseUrl) {
      setFormError(t('plugins.accounts.custom.editor.baseUrlRequired'));
      return;
    }
    const parsedApiKeys = parseCustomChannelApiKeys(apiKey);
    if (parsedApiKeys.length === 0) {
      setFormError(t('plugins.accounts.custom.editor.apiKeyRequired'));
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
      const saved = channel
        ? await updateCustomChannel({
          id: channel.id,
          name: trimmedName,
          protocol,
          baseUrl: trimmedBaseUrl,
          models: cleanModels,
          enabled,
          remark: remark.trim(),
          keyStrategy,
          apiKeys: parsedApiKeys,
        })
        : await createCustomChannel({
          name: trimmedName,
          protocol,
          baseUrl: trimmedBaseUrl,
          apiKey: parsedApiKeys.join('\n'),
          models: cleanModels,
          enabled,
          remark: remark.trim(),
          keyStrategy,
        });
      onSaved(saved);
    } catch (error) {
      setFormError(
        t('plugins.accounts.custom.editor.saveFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setSaving(false);
    }
  };

  const isEditing = Boolean(channel);

  return (
    <Modal
      open={open}
      title={isEditing
        ? t('plugins.accounts.custom.editor.editTitle')
        : t('plugins.accounts.custom.editor.createTitle')}
      width="min(1040px, 92vw)"
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        <div className={styles.sectionCard}>
          <div className={styles.presetSection}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.editor.presetLabel')}
            </span>
            <div className={styles.presetBar}>
              {CUSTOM_CHANNEL_PRESETS.map((preset) => (
                <button
                  key={preset.id}
                  type="button"
                  className={`${styles.presetChip} ${
                    preset.baseUrl && baseUrl.trim() === preset.baseUrl
                      && protocol === preset.protocol
                      ? styles.presetChipActive
                      : ''
                  }`}
                  onClick={() => applyPreset(preset.id)}
                >
                  {preset.id === 'blank'
                    ? t('plugins.accounts.custom.preset.blank')
                    : preset.label}
                </button>
              ))}
            </div>
            <span className={styles.sectionHint}>
              {t('plugins.accounts.custom.editor.presetHint')}
            </span>
          </div>

          <div className={styles.formFieldRow}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.editor.name')}
            </span>
            <div className={styles.formControl}>
              <Input
                value={name}
                onChange={(event) => setName(event.target.value)}
                placeholder={t('plugins.accounts.custom.editor.namePlaceholder')}
                maxLength={80}
              />
            </div>
          </div>

          <div className={styles.formFieldRow}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.editor.protocol')}
            </span>
            <div className={styles.formControl}>
              <Select<CustomChannelProtocol>
                value={protocol}
                options={protocolOptions}
                onChange={setProtocol}
                className={styles.selectWide}
              />
            </div>
          </div>

          <div className={styles.formFieldRow}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.editor.baseUrl')}
            </span>
            <div className={styles.formControl}>
              <Input
                value={baseUrl}
                onChange={(event) => setBaseUrl(event.target.value)}
                placeholder="https://api.example.com/v1"
              />
            </div>
          </div>

          <div className={`${styles.formFieldRow} ${styles.apiKeyFieldRow}`}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.editor.apiKey')}
            </span>
            <div className={styles.formControl}>
              <Input.TextArea
                className={styles.apiKeyTextarea}
                autoSize={{ minRows: 2, maxRows: 5 }}
                value={apiKey}
                onChange={(event) => setApiKey(event.target.value)}
                placeholder={t('plugins.accounts.custom.editor.apiKeyMultiPlaceholder')}
                autoComplete="new-password"
              />
              <span className={styles.sectionHint}>
                {isEditing
                  ? t('plugins.accounts.custom.editor.apiKeyEditHint')
                  : t('plugins.accounts.custom.editor.apiKeyMultiHint')}
              </span>
              {isEditing && channel && channel.disabledApiKeys.length > 0 ? (
                <span className={styles.apiKeyPreview}>
                  {t('plugins.accounts.custom.editor.disabledKeyHint', {
                    count: channel.disabledApiKeys.length,
                  })}
                </span>
              ) : null}
            </div>
          </div>

          <div className={styles.formFieldRow}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.editor.keyStrategy')}
            </span>
            <div className={styles.formControl}>
              <Select<ChannelScheduleStrategy>
                value={keyStrategy}
                options={keyStrategyOptions}
                onChange={setKeyStrategy}
                className={styles.selectStrategy}
              />
              <span className={styles.sectionHint}>
                {t('plugins.accounts.custom.editor.keyStrategyHint')}
              </span>
            </div>
          </div>

          <div className={styles.formFieldRow}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.editor.enabled')}
            </span>
            <div className={styles.formControl}>
              <Switch
                size="small"
                checked={enabled}
                aria-label={t('plugins.accounts.custom.editor.enabled')}
                onChange={setEnabled}
              />
              <span className={styles.sectionHint}>
                {t('plugins.accounts.custom.editor.enabledHint')}
              </span>
            </div>
          </div>

          <div className={styles.formFieldRow}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.editor.remark')}
            </span>
            <div className={styles.formControl}>
              <Input
                value={remark}
                onChange={(event) => setRemark(event.target.value)}
                placeholder={t('plugins.accounts.custom.editor.remarkPlaceholder')}
                maxLength={200}
              />
            </div>
          </div>
        </div>

        <div className={styles.sectionCard}>
          <ChannelModelsEditor
            channelId={channel?.id}
            protocol={protocol}
            baseUrl={baseUrl}
            apiKey={apiKey}
            models={models}
            onChange={setModels}
          />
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
            disabled={saving}
            onClick={() => void handleSave()}
          >
            <Save size={15} aria-hidden="true" />
            <span>
              {saving
                ? t('plugins.accounts.custom.editor.saving')
                : isEditing
                  ? t('plugins.accounts.custom.editor.save')
                  : t('plugins.accounts.custom.editor.create')}
            </span>
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default CustomChannelEditorModal;
