import React from 'react';
import { App, Checkbox, Input, InputNumber, Modal, Select, Tooltip } from 'antd';
import { Save, Sparkles } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import ImeSafeAutoComplete from '@/components/common/ImeSafeAutoComplete';
import {
  findPresetModelById,
  getPresetModelsVersion,
  PRESET_MODELS,
  subscribePresetModels,
  type PresetModel,
} from '@/constants/presetModels';
import {
  resolvePluginModelRouteCost,
  upsertPluginModelRoute,
  type ModelRouteModelType,
  type PluginModelRouteCard,
  type PluginModelRouteCost,
  type PluginModelRouteRecord,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  collectPresetModelsForDeveloper,
  DEFAULT_MODEL_ROUTE_CARD,
  isBuiltinModelRouteDeveloper,
  mergeModelRouteCost,
  MODEL_DEVELOPER_BRAND,
  MODEL_ROUTE_DEVELOPER_ORDER,
  MODEL_ROUTE_REASONING_EFFORTS,
  modelRouteDeveloperLabel,
  normalizeModelRouteCard,
  normalizeModelRouteCost,
  presetModelToRouteFields,
  type ModelRouteReasoningEffort,
} from '../utils/modelRouteHelpers';
import PluginIcon from './PluginIcon';
import modalStyles from './PluginModals.module.less';
import styles from './ModelRouterModals.module.less';

interface ModelRouteEditorModalProps {
  open: boolean;
  /** The route whose model info is edited; `null` opens a blank create form. */
  route: PluginModelRouteRecord | null;
  onClose: () => void;
  onSaved: (route: PluginModelRouteRecord) => void;
}

const INPUT_MODALITIES = ['text', 'image', 'audio', 'video', 'pdf'] as const;
const OUTPUT_MODALITIES = ['text', 'image', 'audio'] as const;
const CONTEXT_QUICK_VALUES = [128_000, 200_000, 400_000, 1_000_000];
const OUTPUT_QUICK_VALUES = [8_000, 32_000, 64_000, 128_000];

/** Compact token count used inside the preset dropdown and quick presets. */
const formatTokenCount = (value: number): string => {
  if (value >= 1_000_000) {
    const millions = value / 1_000_000;
    return `${Number.isInteger(millions) ? millions : millions.toFixed(1)}M`;
  }
  if (value >= 1_000) {
    return `${Math.round(value / 1_000)}K`;
  }
  return String(value);
};

const MODEL_TYPE_OPTIONS: ModelRouteModelType[] = ['chat', 'embedding', 'rerank', 'image'];

/** Editable pricing columns, matching {@link PluginModelRouteCost}. */
type ModelRouteCostField = 'input' | 'output' | 'cacheRead' | 'cacheWrite';

const ModelRouteEditorModal: React.FC<ModelRouteEditorModalProps> = ({
  open,
  route,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();

  const lastInitRef = React.useRef<string | null>(null);
  // Invalidates in-flight pricing lookups when the dialog closes or resets.
  const pricingRequestSeqRef = React.useRef(0);
  const openRef = React.useRef(open);

  const [developer, setDeveloper] = React.useState('');
  const [modelId, setModelId] = React.useState('');
  const [displayName, setDisplayName] = React.useState('');
  const [modelType, setModelType] = React.useState<ModelRouteModelType>('chat');
  const [remark, setRemark] = React.useState('');
  const [modelCard, setModelCard] = React.useState<PluginModelRouteCard>(
    DEFAULT_MODEL_ROUTE_CARD,
  );
  const [saving, setSaving] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);

  const presetModelsVersion = React.useSyncExternalStore(
    subscribePresetModels,
    getPresetModelsVersion,
    getPresetModelsVersion,
  );

  React.useEffect(() => {
    openRef.current = open;
    if (!open) {
      lastInitRef.current = null;
      pricingRequestSeqRef.current += 1;
      return;
    }
    const initKey = route?.id ?? 'new';
    if (lastInitRef.current === initKey) {
      return;
    }
    lastInitRef.current = initKey;
    pricingRequestSeqRef.current += 1;

    if (route) {
      setDeveloper(route.developer ?? '');
      setModelId(route.modelId);
      setDisplayName(route.displayName);
      setModelType(route.modelType ?? 'chat');
      setRemark(route.remark ?? '');
      setModelCard(normalizeModelRouteCard(route.modelCard));
    } else {
      setDeveloper('');
      setModelId('');
      setDisplayName('');
      setModelType('chat');
      setRemark('');
      setModelCard({ ...DEFAULT_MODEL_ROUTE_CARD });
    }
    setSaving(false);
    setFormError(null);
  }, [open, route]);

  const developerOptions = React.useMemo(
    () => MODEL_ROUTE_DEVELOPER_ORDER.map((key) => ({
      value: key,
      label: modelRouteDeveloperLabel(key, t),
    })),
    [t],
  );

  const modelTypeOptions = React.useMemo(() => MODEL_TYPE_OPTIONS.map((value) => ({
    value,
    label: value === 'embedding'
      ? t('plugins.routes.modelType.embedding')
      : value === 'rerank'
        ? t('plugins.routes.modelType.rerank')
        : value === 'image'
          ? t('plugins.routes.modelType.image')
          : t('plugins.routes.modelType.chat'),
  })), [t]);

  const presetModels = React.useMemo(() => {
    void presetModelsVersion;
    return collectPresetModelsForDeveloper(PRESET_MODELS, developer);
  }, [developer, presetModelsVersion]);

  const presetById = React.useMemo(
    () => new Map(presetModels.map((preset) => [preset.id, preset])),
    [presetModels],
  );

  const presetOptions = React.useMemo(() => presetModels.map((preset) => ({
    value: preset.id,
    label: preset.name?.trim() || preset.id,
  })), [presetModels]);

  const matchedPreset = React.useMemo(() => {
    void presetModelsVersion;
    return modelId.trim() ? findPresetModelById(modelId.trim()) : undefined;
  }, [modelId, presetModelsVersion]);

  const modelIdChanged = route !== null && modelId.trim() !== route.modelId;

  /**
   * Fill cost from the gateway's pricing table in the background.
   *
   * The preset-derived cost stays visible immediately; the response only
   * refines it when it is still the latest lookup for this dialog.
   */
  const resolvePresetPricing = async (
    targetModelId: string,
    fallbackCost: PluginModelRouteCost | null | undefined,
  ) => {
    const requestSeq = pricingRequestSeqRef.current + 1;
    pricingRequestSeqRef.current = requestSeq;
    try {
      const resolvedPricing = await resolvePluginModelRouteCost(targetModelId);
      if (
        !resolvedPricing
        || pricingRequestSeqRef.current !== requestSeq
        || !openRef.current
      ) {
        return;
      }
      setModelCard((current) => ({
        ...current,
        cost: mergeModelRouteCost(resolvedPricing, fallbackCost),
      }));
    } catch {
      // Pricing is best-effort; a miss must not interrupt editing.
    }
  };

  const applyPresetFields = (preset: PresetModel) => {
    const fields = presetModelToRouteFields(preset, developer);
    setModelId(fields.modelId);
    setDisplayName(fields.displayName);
    if (!developer.trim()) {
      setDeveloper(fields.developer);
    }
    setModelType(fields.modelType);
    setModelCard(fields.modelCard);
    void resolvePresetPricing(fields.modelId, fields.modelCard.cost);
  };

  const handleModelIdSelect = (value: string) => {
    const preset = presetById.get(value);
    if (preset) {
      applyPresetFields(preset);
    }
  };

  const handleRefillFromPreset = () => {
    if (!matchedPreset) {
      return;
    }
    const fields = presetModelToRouteFields(matchedPreset, developer);
    setModelCard(fields.modelCard);
    void resolvePresetPricing(fields.modelId, fields.modelCard.cost);
  };

  const patchCard = (patch: Partial<PluginModelRouteCard>) => {
    setModelCard((current) => ({ ...current, ...patch }));
  };

  const patchCost = (field: ModelRouteCostField, value: number | null) => {
    pricingRequestSeqRef.current += 1;
    setModelCard((current) => ({
      ...current,
      cost: normalizeModelRouteCost({ ...(current.cost ?? {}), [field]: value }),
    }));
  };

  const toggleInputModality = (modality: string, checked: boolean) => {
    setModelCard((current) => {
      const inputModalities = checked
        ? (current.inputModalities.includes(modality)
          ? current.inputModalities
          : [...current.inputModalities, modality])
        : current.inputModalities.filter((value) => value !== modality);
      if (modality === 'image') {
        return { ...current, inputModalities, vision: checked };
      }
      return { ...current, inputModalities };
    });
  };

  const toggleOutputModality = (modality: string, checked: boolean) => {
    setModelCard((current) => ({
      ...current,
      outputModalities: checked
        ? (current.outputModalities.includes(modality)
          ? current.outputModalities
          : [...current.outputModalities, modality])
        : current.outputModalities.filter((value) => value !== modality),
    }));
  };

  const toggleVision = (checked: boolean) => {
    setModelCard((current) => {
      const inputModalities = checked
        ? (current.inputModalities.includes('image')
          ? current.inputModalities
          : [...current.inputModalities, 'image'])
        : current.inputModalities.filter((value) => value !== 'image');
      return { ...current, vision: checked, inputModalities };
    });
  };

  const toggleReasoningEffort = (
    level: ModelRouteReasoningEffort,
    checked: boolean,
  ) => {
    setModelCard((current) => {
      const selected = new Set(current.reasoningEfforts ?? []);
      if (checked) {
        selected.add(level);
      } else {
        selected.delete(level);
      }
      return {
        ...current,
        reasoningEfforts: MODEL_ROUTE_REASONING_EFFORTS.filter(
          (candidate) => selected.has(candidate),
        ),
        // Picking a real thinking level implies the model reasons; clearing
        // levels must not silently turn the capability back off.
        reasoning: checked && level !== 'none' ? true : current.reasoning,
      };
    });
  };

  const modalityLabel = (modality: string): string => {
    switch (modality) {
      case 'image':
        return t('plugins.routes.editor.modality.image');
      case 'audio':
        return t('plugins.routes.editor.modality.audio');
      case 'video':
        return t('plugins.routes.editor.modality.video');
      case 'pdf':
        return t('plugins.routes.editor.modality.pdf');
      default:
        return t('plugins.routes.editor.modality.text');
    }
  };

  const handleSave = async () => {
    const trimmedModelId = modelId.trim();
    if (!trimmedModelId) {
      setFormError(t('plugins.routes.editor.modelIdRequired'));
      return;
    }

    setSaving(true);
    setFormError(null);
    try {
      const saved = await upsertPluginModelRoute({
        id: route?.id ?? null,
        modelId: trimmedModelId,
        displayName: displayName.trim(),
        developer: developer.trim(),
        modelType,
        remark: remark.trim(),
        modelCard,
        // Enablement is owned by the list row; a new route starts enabled and
        // an existing route keeps whatever the row switch last persisted.
        ...(route ? {} : { enabled: true }),
      });
      message.success(route
        ? t('plugins.routes.editor.saveSuccess')
        : t('plugins.routes.editor.addSuccess'));
      onSaved(saved);
    } catch (error) {
      setFormError(
        t('plugins.routes.editor.saveFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setSaving(false);
    }
  };

  const renderPresetOption = (option: { value?: string | number; label?: React.ReactNode }) => {
    const preset = presetById.get(String(option.value ?? ''));
    if (!preset) {
      return <span>{option.label}</span>;
    }
    return (
      <span className={styles.presetOption}>
        <span className={styles.presetOptionId}>{preset.id}</span>
        {preset.name && preset.name !== preset.id ? (
          <span className={styles.presetOptionName}>{preset.name}</span>
        ) : null}
        {preset.contextLimit ? (
          <span className={styles.presetOptionMeta}>{formatTokenCount(preset.contextLimit)}</span>
        ) : null}
      </span>
    );
  };

  const renderDeveloperOption = (option: { value?: string | number; label?: React.ReactNode }) => {
    const key = String(option.value ?? '');
    const brand = isBuiltinModelRouteDeveloper(key) ? MODEL_DEVELOPER_BRAND[key] : key;
    return (
      <span className={styles.providerOption}>
        <PluginIcon icon="" name={brand} size={18} monochrome />
        <span className={styles.providerOptionText}>
          <span className={styles.providerOptionName}>{option.label}</span>
        </span>
      </span>
    );
  };

  return (
    <Modal
      open={open}
      title={route
        ? t('plugins.routes.editor.editTitle')
        : t('plugins.routes.editor.createTitle')}
      width="min(1140px, 92vw)"
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      rootClassName={styles.modalRoot}
    >
      <div className={modalStyles.content}>
        <div className={modalStyles.sectionCard}>
          <div className={styles.editorGrid}>
            <div className={styles.editorColumn}>
              <div className={styles.verticalField}>
                <span className={modalStyles.formLabel}>
                  {t('plugins.routes.editor.developer')}
                </span>
                <ImeSafeAutoComplete
                  allowClear
                  value={developer}
                  options={developerOptions}
                  placeholder={t('plugins.routes.editor.developerPlaceholder')}
                  style={{ width: '100%' }}
                  onChange={(value) => setDeveloper(value ?? '')}
                  optionRender={renderDeveloperOption}
                  filterOption={(inputValue, option) => {
                    const label = String(option?.label ?? '').toLowerCase();
                    const value = String(option?.value ?? '').toLowerCase();
                    const needle = inputValue.toLowerCase();
                    return label.includes(needle) || value.includes(needle);
                  }}
                />
                <span className={modalStyles.sectionHint}>
                  {t('plugins.routes.editor.developerHint')}
                </span>
              </div>

              <div className={styles.verticalField}>
                <span className={modalStyles.formLabel}>
                  {t('plugins.routes.editor.modelId')}
                </span>
                <ImeSafeAutoComplete
                  allowClear
                  value={modelId}
                  options={presetOptions}
                  placeholder={t('plugins.routes.editor.modelIdPlaceholder')}
                  style={{ width: '100%' }}
                  onChange={(value) => setModelId(value ?? '')}
                  onSelect={(value) => handleModelIdSelect(String(value))}
                  optionRender={renderPresetOption}
                  filterOption={(inputValue, option) => {
                    const preset = presetById.get(String(option?.value ?? ''));
                    const haystack = `${option?.value ?? ''} ${preset?.name ?? ''}`.toLowerCase();
                    return haystack.includes(inputValue.toLowerCase());
                  }}
                />
                <span className={modalStyles.sectionHint}>
                  {t('plugins.routes.editor.presetHint')}
                </span>
                {modelIdChanged ? (
                  <span className={styles.fieldWarning}>
                    {t('plugins.routes.editor.modelIdChangedHint')}
                  </span>
                ) : null}
              </div>

              <div className={styles.verticalField}>
                <span className={modalStyles.formLabel}>
                  {t('plugins.routes.editor.displayName')}
                </span>
                <Input
                  className={styles.fieldInput}
                  value={displayName}
                  onChange={(event) => setDisplayName(event.target.value)}
                  placeholder={t('plugins.routes.editor.displayNamePlaceholder')}
                />
              </div>

              <div className={styles.verticalField}>
                <span className={modalStyles.formLabel}>
                  {t('plugins.routes.editor.modelType')}
                </span>
                <Select<ModelRouteModelType>
                  className={styles.selectFull}
                  value={modelType}
                  options={modelTypeOptions}
                  onChange={setModelType}
                />
              </div>

              <div className={styles.verticalField}>
                <span className={modalStyles.formLabel}>
                  {t('plugins.routes.editor.remark')}
                </span>
                <Input.TextArea
                  className={styles.fieldInput}
                  rows={3}
                  value={remark}
                  onChange={(event) => setRemark(event.target.value)}
                  placeholder={t('plugins.routes.editor.remarkPlaceholder')}
                />
              </div>
            </div>

            <div className={`${styles.editorColumn} ${styles.editorColumnRight}`}>
              <div className={styles.editorCardHeader}>
                <div className={styles.editorCardHeading}>
                  <h3 className={modalStyles.sectionTitle}>
                    {t('plugins.routes.editor.modelCardTitle')}
                  </h3>
                  <p className={modalStyles.sectionHint}>
                    {t('plugins.routes.editor.modelCardHint')}
                  </p>
                </div>
                <Tooltip
                  title={matchedPreset ? undefined : t('plugins.routes.editor.refillUnavailable')}
                >
                  <span className={styles.refillHost}>
                    <button
                      type="button"
                      className={modalStyles.textButton}
                      disabled={!matchedPreset}
                      onClick={handleRefillFromPreset}
                    >
                      <Sparkles size={13} aria-hidden="true" />
                      <span>{t('plugins.routes.editor.refillFromPreset')}</span>
                    </button>
                  </span>
                </Tooltip>
              </div>

              <div className={styles.editorGroup}>
                <span className={styles.cardFieldLabel}>
                  {t('plugins.routes.editor.capabilities')}
                </span>
                <div className={styles.capabilityGrid}>
                  <Checkbox
                    checked={modelCard.toolCall}
                    onChange={(event) => patchCard({ toolCall: event.target.checked })}
                  >
                    {t('plugins.routes.editor.toolCall')}
                  </Checkbox>
                  <Checkbox
                    checked={modelCard.vision}
                    onChange={(event) => toggleVision(event.target.checked)}
                  >
                    {t('plugins.routes.editor.vision')}
                  </Checkbox>
                  <Checkbox
                    checked={modelCard.reasoning}
                    onChange={(event) => patchCard({ reasoning: event.target.checked })}
                  >
                    {t('plugins.routes.editor.reasoning')}
                  </Checkbox>
                  <Checkbox
                    checked={modelCard.temperature}
                    onChange={(event) => patchCard({ temperature: event.target.checked })}
                  >
                    {t('plugins.routes.editor.temperature')}
                  </Checkbox>
                </div>
              </div>

              <div className={styles.editorGroup}>
                <span className={styles.cardFieldLabel}>
                  {t('plugins.routes.editor.reasoningEfforts')}
                </span>
                <div className={styles.effortGrid}>
                  {MODEL_ROUTE_REASONING_EFFORTS.map((level) => (
                    <Checkbox
                      key={level}
                      checked={(modelCard.reasoningEfforts ?? []).includes(level)}
                      onChange={(event) => toggleReasoningEffort(
                        level,
                        event.target.checked,
                      )}
                    >
                      {level}
                    </Checkbox>
                  ))}
                </div>
                <span className={modalStyles.sectionHint}>
                  {t('plugins.routes.editor.reasoningEffortsHint')}
                </span>
              </div>

              <div className={styles.editorGroup}>
                <div className={styles.modalityGrid}>
                  <div className={styles.modalityColumn}>
                    <span className={styles.cardFieldLabel}>
                      {t('plugins.routes.editor.inputModalities')}
                    </span>
                    <div className={styles.modalityList}>
                      {INPUT_MODALITIES.map((modality) => (
                        <Checkbox
                          key={modality}
                          checked={modelCard.inputModalities.includes(modality)}
                          onChange={(event) => toggleInputModality(
                            modality,
                            event.target.checked,
                          )}
                        >
                          {modalityLabel(modality)}
                        </Checkbox>
                      ))}
                    </div>
                  </div>
                  <div className={styles.modalityColumn}>
                    <span className={styles.cardFieldLabel}>
                      {t('plugins.routes.editor.outputModalities')}
                    </span>
                    <div className={styles.modalityList}>
                      {OUTPUT_MODALITIES.map((modality) => (
                        <Checkbox
                          key={modality}
                          checked={modelCard.outputModalities.includes(modality)}
                          onChange={(event) => toggleOutputModality(
                            modality,
                            event.target.checked,
                          )}
                        >
                          {modalityLabel(modality)}
                        </Checkbox>
                      ))}
                    </div>
                  </div>
                </div>
              </div>

              <div className={styles.editorGroup}>
                <div className={styles.limitGrid}>
                  <div className={styles.limitField}>
                    <span className={styles.cardFieldLabel}>
                      {t('plugins.routes.editor.contextLimit')}
                    </span>
                    <InputNumber
                      className={styles.limitInput}
                      min={1}
                      precision={0}
                      value={modelCard.contextLimit ?? null}
                      placeholder="200000"
                      aria-label={t('plugins.routes.editor.contextLimit')}
                      onChange={(value) => patchCard({
                        contextLimit: typeof value === 'number' ? value : null,
                      })}
                    />
                    <div className={styles.limitQuickRow}>
                      {CONTEXT_QUICK_VALUES.map((value) => (
                        <button
                          key={value}
                          type="button"
                          className={modalStyles.textButton}
                          onClick={() => patchCard({ contextLimit: value })}
                        >
                          {formatTokenCount(value)}
                        </button>
                      ))}
                      {modelCard.contextLimit ? (
                        <span className={styles.limitMeta}>
                          {t('plugins.routes.editor.tokenCount', {
                            value: modelCard.contextLimit.toLocaleString(),
                          })}
                        </span>
                      ) : null}
                    </div>
                  </div>
                  <div className={styles.limitField}>
                    <span className={styles.cardFieldLabel}>
                      {t('plugins.routes.editor.maxOutputTokens')}
                    </span>
                    <InputNumber
                      className={styles.limitInput}
                      min={1}
                      precision={0}
                      value={modelCard.maxOutputTokens ?? null}
                      placeholder="64000"
                      aria-label={t('plugins.routes.editor.maxOutputTokens')}
                      onChange={(value) => patchCard({
                        maxOutputTokens: typeof value === 'number' ? value : null,
                      })}
                    />
                    <div className={styles.limitQuickRow}>
                      {OUTPUT_QUICK_VALUES.map((value) => (
                        <button
                          key={value}
                          type="button"
                          className={modalStyles.textButton}
                          onClick={() => patchCard({ maxOutputTokens: value })}
                        >
                          {formatTokenCount(value)}
                        </button>
                      ))}
                      {modelCard.maxOutputTokens ? (
                        <span className={styles.limitMeta}>
                          {t('plugins.routes.editor.tokenCount', {
                            value: modelCard.maxOutputTokens.toLocaleString(),
                          })}
                        </span>
                      ) : null}
                    </div>
                  </div>
                </div>
              </div>

              <div className={styles.editorGroup}>
                <div className={styles.costGrid}>
                  <div className={styles.costField}>
                    <span className={styles.cardFieldLabel}>
                      {t('plugins.routes.editor.costInput')}
                    </span>
                    <InputNumber
                      className={styles.limitInput}
                      min={0}
                      step={0.01}
                      value={modelCard.cost?.input ?? null}
                      placeholder="0.00"
                      aria-label={t('plugins.routes.editor.costInput')}
                      onChange={(value) => patchCost(
                        'input',
                        typeof value === 'number' ? value : null,
                      )}
                    />
                  </div>
                  <div className={styles.costField}>
                    <span className={styles.cardFieldLabel}>
                      {t('plugins.routes.editor.costOutput')}
                    </span>
                    <InputNumber
                      className={styles.limitInput}
                      min={0}
                      step={0.01}
                      value={modelCard.cost?.output ?? null}
                      placeholder="0.00"
                      aria-label={t('plugins.routes.editor.costOutput')}
                      onChange={(value) => patchCost(
                        'output',
                        typeof value === 'number' ? value : null,
                      )}
                    />
                  </div>
                  <div className={styles.costField}>
                    <span className={styles.cardFieldLabel}>
                      {t('plugins.routes.editor.costCacheRead')}
                    </span>
                    <InputNumber
                      className={styles.limitInput}
                      min={0}
                      step={0.01}
                      value={modelCard.cost?.cacheRead ?? null}
                      placeholder="0.00"
                      aria-label={t('plugins.routes.editor.costCacheRead')}
                      onChange={(value) => patchCost(
                        'cacheRead',
                        typeof value === 'number' ? value : null,
                      )}
                    />
                  </div>
                  <div className={styles.costField}>
                    <span className={styles.cardFieldLabel}>
                      {t('plugins.routes.editor.costCacheWrite')}
                    </span>
                    <InputNumber
                      className={styles.limitInput}
                      min={0}
                      step={0.01}
                      value={modelCard.cost?.cacheWrite ?? null}
                      placeholder="0.00"
                      aria-label={t('plugins.routes.editor.costCacheWrite')}
                      onChange={(value) => patchCost(
                        'cacheWrite',
                        typeof value === 'number' ? value : null,
                      )}
                    />
                  </div>
                </div>
              </div>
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
            disabled={saving}
            onClick={() => void handleSave()}
          >
            <Save size={15} aria-hidden="true" />
            <span>
              {saving
                ? t('plugins.routes.editor.saving')
                : t('plugins.routes.editor.save')}
            </span>
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default ModelRouteEditorModal;
