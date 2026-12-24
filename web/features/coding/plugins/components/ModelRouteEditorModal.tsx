import React from 'react';
import { App, Checkbox, Input, InputNumber, Modal, Select, Tooltip } from 'antd';
import { Save, Sparkles, Undo2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import ImeSafeAutoComplete from '@/components/common/ImeSafeAutoComplete';
import {
  getPresetModelsVersion,
  MODELS_DEV_CATALOG_MODELS,
  PRESET_MODELS,
  subscribePresetModels,
  type PresetModel,
} from '@/constants/presetModels';
import {
  deleteModelPricing,
  resolvePluginModelRouteCost,
  upsertModelPricing,
  upsertPluginModelRoute,
  type ModelRouteModelType,
  type PluginModelRouteCard,
  type PluginModelRouteRecord,
  type PluginModelRouteResolvedPricing,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  collectModelRoutePresets,
  decideGlobalPricingMutation,
  DEFAULT_MODEL_ROUTE_CARD,
  EMPTY_MODEL_ROUTE_PRICING_DRAFT,
  findModelRoutePresetById,
  isBuiltinModelRouteDeveloper,
  MODEL_DEVELOPER_BRAND,
  MODEL_ROUTE_DEVELOPER_ORDER,
  MODEL_ROUTE_MODEL_TYPES,
  MODEL_ROUTE_REASONING_EFFORTS,
  modelRouteDeveloperLabel,
  modelRouteModelTypeLabel,
  normalizeModelRouteCard,
  normalizePricingDraftValue,
  presetModelToRouteFields,
  pricingDraftFromResolved,
  pricingDraftsEqual,
  type ModelRoutePricingDraft,
  type ModelRoutePricingField,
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
const OUTPUT_MODALITIES = ['text', 'image', 'audio', 'video'] as const;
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

/** How long a hand-edited model ID waits before its pricing lookup runs. */
const PRICING_LOOKUP_DEBOUNCE_MS = 250;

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
  // Model ID whose lookup was last requested; suppresses duplicate debounces.
  const requestedPricingModelIdRef = React.useRef<string | null>(null);
  const openRef = React.useRef(open);
  const pricingDirtyRef = React.useRef(false);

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
  const [resolvedPricing, setResolvedPricing] =
    React.useState<PluginModelRouteResolvedPricing | null>(null);
  // Model ID whose resolved pricing is stored in state.
  const [resolvedPricingModelId, setResolvedPricingModelId] =
    React.useState<string | null>(null);
  const [initialPricingDraft, setInitialPricingDraft] =
    React.useState<ModelRoutePricingDraft>({ ...EMPTY_MODEL_ROUTE_PRICING_DRAFT });
  const [pricingDraft, setPricingDraft] =
    React.useState<ModelRoutePricingDraft>({ ...EMPTY_MODEL_ROUTE_PRICING_DRAFT });
  const [pricingDirty, setPricingDirty] = React.useState(false);
  const [pricingLoading, setPricingLoading] = React.useState(false);

  pricingDirtyRef.current = pricingDirty;

  const presetModelsVersion = React.useSyncExternalStore(
    subscribePresetModels,
    getPresetModelsVersion,
    getPresetModelsVersion,
  );

  /**
   * Resolve the global pricing row for one model ID.
   *
   * The resolved metadata and the revert baseline always refresh; the draft
   * itself is only overwritten when `resetDraft` is set, so a user-modified
   * draft survives a background lookup. Stale responses lose to the sequence.
   */
  const performPricingLookup = async (
    targetModelId: string,
    options: { resetDraft: boolean },
  ) => {
    const trimmedModelId = targetModelId.trim();
    requestedPricingModelIdRef.current = trimmedModelId;
    const requestSeq = pricingRequestSeqRef.current + 1;
    pricingRequestSeqRef.current = requestSeq;
    setPricingLoading(true);
    if (options.resetDraft) {
      // A reset-type lookup (open, preset, refill) drops local edits right
      // away so saving mid-flight cannot write the previous draft.
      pricingDirtyRef.current = false;
      setPricingDirty(false);
    }
    try {
      const resolved = trimmedModelId
        ? await resolvePluginModelRouteCost(trimmedModelId)
        : null;
      if (pricingRequestSeqRef.current !== requestSeq || !openRef.current) {
        return;
      }
      setResolvedPricing(resolved);
      setResolvedPricingModelId(trimmedModelId);
      const baseline = pricingDraftFromResolved(resolved);
      setInitialPricingDraft(baseline);
      // A user who typed during the lookup wins; the baseline still moved.
      if (options.resetDraft && !pricingDirtyRef.current) {
        setPricingDraft({ ...baseline });
        setPricingDirty(false);
      }
    } catch {
      // A pricing miss or transport error only means "no global source"; the
      // editor keeps working with an empty baseline.
      if (pricingRequestSeqRef.current !== requestSeq || !openRef.current) {
        return;
      }
      setResolvedPricing(null);
      setResolvedPricingModelId(trimmedModelId);
      setInitialPricingDraft({ ...EMPTY_MODEL_ROUTE_PRICING_DRAFT });
      if (options.resetDraft && !pricingDirtyRef.current) {
        setPricingDraft({ ...EMPTY_MODEL_ROUTE_PRICING_DRAFT });
        setPricingDirty(false);
      }
    } finally {
      if (pricingRequestSeqRef.current === requestSeq) {
        setPricingLoading(false);
      }
    }
  };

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
    requestedPricingModelIdRef.current = null;
    setResolvedPricing(null);
    setResolvedPricingModelId(null);
    setInitialPricingDraft({ ...EMPTY_MODEL_ROUTE_PRICING_DRAFT });
    setPricingDraft({ ...EMPTY_MODEL_ROUTE_PRICING_DRAFT });
    setPricingDirty(false);
    setPricingLoading(false);

    if (route) {
      setDeveloper(route.developer ?? '');
      setModelId(route.modelId);
      setDisplayName(route.displayName);
      setModelType(route.modelType ?? 'chat');
      setRemark(route.remark ?? '');
      setModelCard(normalizeModelRouteCard(route.modelCard));
      // Resolve the existing row immediately, not after the typing debounce.
      void performPricingLookup(route.modelId, { resetDraft: true });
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

  /**
   * Follow hand-edited model IDs after a short pause.
   *
   * A clean draft adopts the resolved prices; a dirty draft keeps the user's
   * input while the source metadata and revert baseline refresh in the
   * background.
   */
  React.useEffect(() => {
    if (!open) {
      return;
    }
    const trimmedModelId = modelId.trim();
    if (!trimmedModelId) {
      if (!pricingDirtyRef.current) {
        pricingRequestSeqRef.current += 1;
        requestedPricingModelIdRef.current = null;
        setResolvedPricing(null);
        setResolvedPricingModelId(null);
        setPricingLoading(false);
      }
      return;
    }
    if (requestedPricingModelIdRef.current === trimmedModelId) {
      return;
    }
    const timer = window.setTimeout(() => {
      void performPricingLookup(trimmedModelId, {
        resetDraft: !pricingDirtyRef.current,
      });
    }, PRICING_LOOKUP_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [open, modelId]);

  const developerOptions = React.useMemo(
    () => MODEL_ROUTE_DEVELOPER_ORDER.map((key) => ({
      value: key,
      label: modelRouteDeveloperLabel(key, t),
    })),
    [t],
  );

  const modelTypeOptions = React.useMemo(() => MODEL_ROUTE_MODEL_TYPES.map((value) => ({
    value,
    label: modelRouteModelTypeLabel(value, t),
  })), [t]);

  const presetModels = React.useMemo(() => {
    void presetModelsVersion;
    return collectModelRoutePresets(PRESET_MODELS, {
      developer,
      modelType,
      catalogModels: MODELS_DEV_CATALOG_MODELS,
    });
  }, [developer, modelType, presetModelsVersion]);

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
    return modelId.trim()
      ? findModelRoutePresetById(modelId.trim(), PRESET_MODELS, MODELS_DEV_CATALOG_MODELS)
      : undefined;
  }, [modelId, presetModelsVersion]);

  const modelIdChanged = route !== null && modelId.trim() !== route.modelId;

  const applyPresetFields = (preset: PresetModel) => {
    const fields = presetModelToRouteFields(preset, developer, modelType);
    setModelId(fields.modelId);
    setDisplayName(fields.displayName);
    if (!developer.trim()) {
      setDeveloper(fields.developer);
    }
    setModelType(fields.modelType);
    setModelCard(fields.modelCard);
    // Picking a preset adopts the global price of the chosen model ID.
    void performPricingLookup(fields.modelId, { resetDraft: true });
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
    const fields = presetModelToRouteFields(matchedPreset, developer, modelType);
    setModelType(fields.modelType);
    setModelCard(fields.modelCard);
    void performPricingLookup(fields.modelId, { resetDraft: true });
  };

  const patchCard = (patch: Partial<PluginModelRouteCard>) => {
    setModelCard((current) => ({ ...current, ...patch }));
  };

  const patchPricingDraft = (field: ModelRoutePricingField, value: number | null) => {
    const nextDraft = {
      ...pricingDraft,
      [field]: normalizePricingDraftValue(value),
    };
    const nextDirty = !pricingDraftsEqual(nextDraft, initialPricingDraft);
    pricingDirtyRef.current = nextDirty;
    setPricingDraft(nextDraft);
    setPricingDirty(nextDirty);
  };

  const handleRevertPricing = () => {
    pricingDirtyRef.current = false;
    setPricingDraft({ ...initialPricingDraft });
    setPricingDirty(false);
  };

  const trimmedModelId = modelId.trim();
  const resolvedPricingForCurrentModel = resolvedPricingModelId === trimmedModelId
    ? resolvedPricing
    : null;
  const pricingLookupPending = Boolean(trimmedModelId)
    && resolvedPricingModelId !== trimmedModelId;

  let pricingStatusText: string;
  let pricingStatusClassName: string;
  if (pricingDirty) {
    pricingStatusText = t('plugins.routes.editor.globalPricingDirty');
    pricingStatusClassName = styles.pricingStatusDirty;
  } else if (pricingLoading || pricingLookupPending) {
    pricingStatusText = t('plugins.routes.editor.globalPricingLoading');
    pricingStatusClassName = styles.pricingStatusLoading;
  } else if (resolvedPricingForCurrentModel?.matchKind === 'exact') {
    pricingStatusText = t('plugins.routes.editor.globalPricingExact');
    pricingStatusClassName = styles.pricingStatusExact;
  } else if (resolvedPricingForCurrentModel?.matchKind === 'fallback') {
    pricingStatusText = t('plugins.routes.editor.globalPricingFallback', {
      model: resolvedPricingForCurrentModel.matchedModelId,
    });
    pricingStatusClassName = styles.pricingStatusFallback;
  } else {
    pricingStatusText = t('plugins.routes.editor.globalPricingMissing');
    pricingStatusClassName = styles.pricingStatusMissing;
  }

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
      const pricingMutation = decideGlobalPricingMutation(
        trimmedModelId,
        displayName,
        pricingDraft,
        initialPricingDraft,
        resolvedPricingForCurrentModel,
        pricingDirty,
      );
      let pricingSyncError: unknown = null;
      try {
        if (pricingMutation.kind === 'upsert') {
          await upsertModelPricing(pricingMutation.pricing);
        } else if (pricingMutation.kind === 'delete') {
          await deleteModelPricing(pricingMutation.modelId);
        }
      } catch (error) {
        pricingSyncError = error;
      }
      if (pricingSyncError !== null) {
        // The route itself is saved; still hand it to the list, and never
        // swallow the pricing failure behind the generic success toast.
        onSaved(saved);
        message.error(t('plugins.routes.editor.globalPricingSyncFailed', {
          error: formatPluginError(pricingSyncError),
        }));
      } else {
        message.success(route
          ? t('plugins.routes.editor.saveSuccess')
          : t('plugins.routes.editor.addSuccess'));
        onSaved(saved);
      }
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
    const displayModelType = preset.compatibleModelTypes?.includes(modelType)
      ? modelType
      : preset.modelType;
    return (
      <span className={styles.presetOption}>
        <span className={styles.presetOptionId} title={preset.id}>{preset.id}</span>
        {preset.name && preset.name !== preset.id ? (
          <span className={styles.presetOptionName}>{preset.name}</span>
        ) : null}
        {preset.modelType !== 'chat' ? (
          <span className={styles.presetOptionType}>
            {modelRouteModelTypeLabel(displayModelType, t)}
          </span>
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
                    const localizedType = preset
                      ? modelRouteModelTypeLabel(preset.modelType, t)
                      : '';
                    const haystack = [
                      option?.value ?? '',
                      preset?.id ?? '',
                      preset?.name ?? '',
                      preset?.modelType ?? '',
                      localizedType,
                    ].join(' ').toLowerCase();
                    return haystack.includes(inputValue.trim().toLowerCase());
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
                <div className={styles.costHeaderRow}>
                  <div className={styles.costHeaderMain}>
                    <span className={styles.cardFieldLabel}>
                      {t('plugins.routes.editor.globalPricing')}
                    </span>
                    <span
                      className={`${styles.pricingStatus} ${pricingStatusClassName}`}
                      title={pricingStatusText}
                    >
                      {pricingStatusText}
                    </span>
                  </div>
                  {pricingDirty ? (
                    <button
                      type="button"
                      className={modalStyles.textButton}
                      onClick={handleRevertPricing}
                    >
                      <Undo2 size={13} aria-hidden="true" />
                      <span>{t('plugins.routes.editor.globalPricingRevert')}</span>
                    </button>
                  ) : null}
                </div>
                <div className={styles.costGrid}>
                  <div className={styles.costField}>
                    <span className={styles.cardFieldLabel}>
                      {t('plugins.routes.editor.costInput')}
                    </span>
                    <InputNumber
                      className={styles.limitInput}
                      min={0}
                      step={0.01}
                      value={pricingDraft.input}
                      placeholder="0.00"
                      aria-label={t('plugins.routes.editor.costInput')}
                      onChange={(value) => patchPricingDraft(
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
                      value={pricingDraft.output}
                      placeholder="0.00"
                      aria-label={t('plugins.routes.editor.costOutput')}
                      onChange={(value) => patchPricingDraft(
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
                      value={pricingDraft.cacheRead}
                      placeholder="0.00"
                      aria-label={t('plugins.routes.editor.costCacheRead')}
                      onChange={(value) => patchPricingDraft(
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
                      value={pricingDraft.cacheWrite}
                      placeholder="0.00"
                      aria-label={t('plugins.routes.editor.costCacheWrite')}
                      onChange={(value) => patchPricingDraft(
                        'cacheWrite',
                        typeof value === 'number' ? value : null,
                      )}
                    />
                  </div>
                </div>
                <p className={styles.costHint}>
                  {t('plugins.routes.editor.globalPricingHint')}
                </p>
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
