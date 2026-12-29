import React from 'react';
import { InlineNotice, Input, Modal, Select } from '@/ui';
import { Save } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  createCustomChannel,
  updateCustomChannel,
  type ChannelScheduleStrategy,
  type CustomChannelModel,
  type CustomChannelProtocol,
  type CustomChannelView,
  type ProxySelection,
} from '@/services';
import { useProxyProfiles } from '@/features/settings/hooks/useProxyProfiles';
import {
  CHANNEL_SCHEDULE_STRATEGIES,
  CUSTOM_CHANNEL_CHAT_PROTOCOLS,
  CUSTOM_CHANNEL_PRESETS,
  CUSTOM_CHANNEL_PROTOCOLS,
  customChannelKeyStrategyLabel,
  defaultEndpointPathForProtocol,
  groupCustomChannelProtocols,
  normalizeChannelTags,
  normalizeCustomChannelModel,
  parseCustomChannelApiKeys,
  type CustomChannelAutoSyncPatch,
} from '../utils/customChannelHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import ChannelTagsInput from './ChannelTagsInput';
import ChannelProxySelect from './ChannelProxySelect';
import CustomChannelModelsWorkspace from './CustomChannelModelsWorkspace';
import {
  endpointProtocolGroupLabel,
  endpointProtocolLabel,
} from './EndpointProtocolBadges';
import styles from './CustomChannelModals.module.less';

interface CustomChannelEditorModalProps {
  open: boolean;
  /** `null` creates a new channel; a row edits it. */
  channel: CustomChannelView | null;
  /** Built-in preset (excluding `blank`) used to prefill a new channel. */
  initialPresetId?: string | null;
  /** Existing tags across channels, offered as autocomplete suggestions. */
  allTags?: string[];
  onClose: () => void;
  onSaved: (channel: CustomChannelView) => void;
}

const CustomChannelEditorModal: React.FC<CustomChannelEditorModalProps> = ({
  open,
  channel,
  initialPresetId = null,
  allTags = [],
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();
  const {
    profiles: proxyProfiles,
    loading: proxyProfilesLoading,
    loadFailed: proxyProfilesLoadFailed,
  } = useProxyProfiles(open);

  const lastInitRef = React.useRef<string | null>(null);
  const [name, setName] = React.useState('');
  const [protocol, setProtocol] = React.useState<CustomChannelProtocol>('openai-chat');
  const [baseUrl, setBaseUrl] = React.useState('');
  const [apiKey, setApiKey] = React.useState('');
  const [keyStrategy, setKeyStrategy] = React.useState<ChannelScheduleStrategy>('round_robin');
  const [proxy, setProxy] = React.useState<ProxySelection>({ mode: 'inherit' });
  const [remark, setRemark] = React.useState('');
  const [tags, setTags] = React.useState<string[]>([]);
  const [models, setModels] = React.useState<CustomChannelModel[]>([]);
  const [autoSyncModels, setAutoSyncModels] = React.useState(false);
  const [autoSyncModelPattern, setAutoSyncModelPattern] = React.useState('');
  const [fetchDrawerOpen, setFetchDrawerOpen] = React.useState(false);
  const [saving, setSaving] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);
  const [presetsExpanded, setPresetsExpanded] = React.useState(false);

  React.useEffect(() => {
    if (!open) {
      lastInitRef.current = null;
      setFetchDrawerOpen(false);
      setTags([]);
      return;
    }
    const initKey = channel?.id ?? `new-channel:${initialPresetId ?? 'blank'}`;
    if (lastInitRef.current === initKey) {
      return;
    }
    lastInitRef.current = initKey;
    const initialPreset = !channel && initialPresetId
      ? CUSTOM_CHANNEL_PRESETS.find(
        (entry) => entry.id === initialPresetId && entry.id !== 'blank',
      ) ?? null
      : null;
    setName(channel?.name ?? initialPreset?.label ?? '');
    setProtocol(channel?.protocol ?? initialPreset?.protocol ?? 'openai-chat');
    setBaseUrl(channel?.baseUrl ?? initialPreset?.baseUrl ?? '');
    setApiKey((channel?.apiKeys ?? []).join('\n'));
    setKeyStrategy(channel?.keyStrategy ?? 'round_robin');
    setProxy(channel?.proxy ?? { mode: 'inherit' });
    setRemark(channel?.remark ?? '');
    setTags(normalizeChannelTags(channel?.tags));
    setModels(channel?.models ?? []);
    setAutoSyncModels(channel?.autoSyncModels ?? false);
    setAutoSyncModelPattern(channel?.autoSyncModelPattern ?? '');
    setFetchDrawerOpen(false);
    setSaving(false);
    setFormError(null);
    setPresetsExpanded(false);
  }, [channel, initialPresetId, open]);

  const handleAutoSyncChange = (patch: CustomChannelAutoSyncPatch) => {
    if (patch.autoSyncModels !== undefined) {
      setAutoSyncModels(patch.autoSyncModels);
    }
    if (patch.autoSyncModelPattern !== undefined) {
      setAutoSyncModelPattern(patch.autoSyncModelPattern);
    }
  };

  const protocolOptions = React.useMemo(() => (
    groupCustomChannelProtocols(CUSTOM_CHANNEL_PROTOCOLS).map((group) => ({
      label: endpointProtocolGroupLabel(t, group.id),
      options: group.protocols.map((value) => ({
        value,
        label: endpointProtocolLabel(t, value),
      })),
    }))
  ), [t]);

  const protocolDefaultPath = defaultEndpointPathForProtocol(protocol);
  const isChatProtocol = CUSTOM_CHANNEL_CHAT_PROTOCOLS.includes(protocol);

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
    const cleanTags = normalizeChannelTags(tags);
    try {
      const saved = channel
        ? await updateCustomChannel({
          id: channel.id,
          name: trimmedName,
          protocol,
          baseUrl: trimmedBaseUrl,
          models: cleanModels,
          remark: remark.trim(),
          tags: cleanTags,
          keyStrategy,
          apiKeys: parsedApiKeys,
          autoSyncModels,
          autoSyncModelPattern: autoSyncModelPattern.trim(),
          proxy,
        })
        : await createCustomChannel({
          name: trimmedName,
          protocol,
          baseUrl: trimmedBaseUrl,
          apiKey: parsedApiKeys.join('\n'),
          models: cleanModels,
          enabled: true,
          remark: remark.trim(),
          tags: cleanTags,
          keyStrategy,
          autoSyncModels,
          autoSyncModelPattern: autoSyncModelPattern.trim(),
          proxy,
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
      width={fetchDrawerOpen ? 'min(1160px, 94vw)' : 'min(780px, 92vw)'}
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      rootClassName={`${styles.modalRoot} ${styles.splitModalRoot}`}
    >
      <div className={styles.splitContent}>
        <CustomChannelModelsWorkspace
          open={open}
          drawerOpen={fetchDrawerOpen}
          onDrawerOpenChange={setFetchDrawerOpen}
          channelId={channel?.id}
          protocol={protocol}
          baseUrl={baseUrl}
          apiKey={apiKey}
          models={models}
          onChange={setModels}
          autoSyncModels={autoSyncModels}
          autoSyncModelPattern={autoSyncModelPattern}
          onAutoSyncChange={handleAutoSyncChange}
          childrenAfter={(
            <>
              <div className={`${styles.formFieldRow} ${styles.editorFieldRow} ${styles.apiKeyFieldRow}`}>
                <span className={styles.formLabel}>
                  {t('plugins.accounts.custom.editor.tags')}
                </span>
                <div className={styles.formControlStack}>
                  <ChannelTagsInput
                    className={styles.tagsSelect}
                    value={tags}
                    onChange={setTags}
                    suggestions={allTags}
                    placeholder={t('plugins.accounts.custom.editor.tagsPlaceholder')}
                    ariaLabel={t('plugins.accounts.custom.editor.tags')}
                  />
                  <span className={styles.sectionHint}>
                    {t('plugins.accounts.custom.editor.tagsHint')}
                  </span>
                </div>
              </div>
              <div className={`${styles.formFieldRow} ${styles.editorFieldRow}`}>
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
              <InlineNotice
                type="info"
                title={t('plugins.accounts.custom.editor.advancedOptionsHint')}
              />
            </>
          )}
        >
          <div className={`${styles.formFieldRow} ${styles.editorFieldRow}`}>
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
              <button
                type="button"
                className={styles.presetToggle}
                aria-expanded={presetsExpanded}
                onClick={() => setPresetsExpanded((current) => !current)}
              >
                {t('plugins.accounts.custom.editor.selectPreset')}
                <span aria-hidden="true">{presetsExpanded ? '▴' : '▾'}</span>
              </button>
            </div>
          </div>
          {presetsExpanded ? (
            <div className={styles.presetExpand}>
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
          ) : null}

          <div className={`${styles.formFieldRow} ${styles.editorFieldRow} ${styles.apiKeyFieldRow}`}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.editor.protocol')}
            </span>
            <div className={styles.formControlStack}>
              <Select<CustomChannelProtocol>
                value={protocol}
                options={protocolOptions}
                onChange={setProtocol}
                className={styles.selectWide}
                popupMatchSelectWidth={false}
              />
              <span className={styles.sectionHint}>
                {t('plugins.accounts.custom.editor.protocolDefaultPath', {
                  path: protocolDefaultPath,
                })}
              </span>
              {!isChatProtocol ? (
                <span className={styles.sectionHint}>
                  {t('plugins.accounts.custom.editor.nonChatProtocolHint')}
                </span>
              ) : null}
            </div>
          </div>

          <div className={`${styles.formFieldRow} ${styles.editorFieldRow}`}>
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

          <div className={`${styles.formFieldRow} ${styles.editorFieldRow} ${styles.apiKeyFieldRow}`}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.editor.apiKey')}
            </span>
            <div className={styles.formControlStack}>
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

          <div className={`${styles.formFieldRow} ${styles.editorFieldRow} ${styles.apiKeyFieldRow}`}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.editor.keyStrategy')}
            </span>
            <div className={styles.formControlStack}>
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

          <div className={`${styles.formFieldRow} ${styles.editorFieldRow}`}>
            <span className={styles.formLabel}>
              {t('plugins.accounts.custom.editor.proxy')}
            </span>
            <div className={styles.formControl}>
              <ChannelProxySelect
                context="custom-channel"
                value={proxy}
                onChange={setProxy}
                profiles={proxyProfiles}
                profilesLoading={proxyProfilesLoading}
                profilesLoadFailed={proxyProfilesLoadFailed}
              />
            </div>
          </div>
        </CustomChannelModelsWorkspace>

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
