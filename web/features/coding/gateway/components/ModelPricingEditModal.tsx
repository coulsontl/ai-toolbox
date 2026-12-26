import React from 'react';
import { Button, Form, Input, Modal, message } from '@/ui';
import { Plus, Save, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import {
  upsertModelPricing,
  type ModelPricing,
  type ModelPricingContextTier,
} from '@/services';
import {
  formatContextTierThreshold,
  isNonNegativeDecimalString,
  multiplyPriceString,
  normalizeModelPricingContextTiers,
  type ModelPricingContextTierValidationError,
} from '../utils/modelPricing';
import styles from './ModelPricingModal.module.less';

interface ModelPricingEditModalProps {
  open: boolean;
  pricing: ModelPricing | null;
  isNew: boolean;
  onClose: () => void;
  onSaved: (pricing: ModelPricing) => void;
}

interface ModelPricingFormValues {
  model_id: string;
  display_name: string;
  input_cost_per_million: string;
  output_cost_per_million: string;
  cache_read_cost_per_million: string;
  cache_creation_cost_per_million: string;
}

type TierPriceField =
  | 'input_cost_per_million'
  | 'output_cost_per_million'
  | 'cache_read_cost_per_million'
  | 'cache_creation_cost_per_million';

interface ContextTierDraft {
  key: string;
  over_tokens: string;
  input_cost_per_million: string;
  output_cost_per_million: string;
  cache_read_cost_per_million: string;
  cache_creation_cost_per_million: string;
  multiplier: string;
}

const QUICK_THRESHOLDS = [100_000, 200_000, 272_000, 512_000] as const;
const QUICK_MULTIPLIERS = ['1.5', '2'] as const;

const costPattern = /^\d+(?:\.\d+)?$/;

const defaultPricing: ModelPricing = {
  model_id: '',
  display_name: '',
  input_cost_per_million: '0',
  output_cost_per_million: '0',
  cache_read_cost_per_million: '0',
  cache_creation_cost_per_million: '0',
  context_tiers: [],
};

const createTierDraft = (key: string, tier?: ModelPricingContextTier): ContextTierDraft => ({
  key,
  over_tokens: tier ? String(tier.over_tokens) : '',
  input_cost_per_million: tier?.input_cost_per_million ?? '',
  output_cost_per_million: tier?.output_cost_per_million ?? '',
  cache_read_cost_per_million: tier?.cache_read_cost_per_million ?? '',
  cache_creation_cost_per_million: tier?.cache_creation_cost_per_million ?? '',
  multiplier: '',
});

const toFormValues = (pricing: ModelPricing): ModelPricingFormValues => ({
  model_id: pricing.model_id,
  display_name: pricing.display_name,
  input_cost_per_million: pricing.input_cost_per_million,
  output_cost_per_million: pricing.output_cost_per_million,
  cache_read_cost_per_million: pricing.cache_read_cost_per_million,
  cache_creation_cost_per_million: pricing.cache_creation_cost_per_million,
});

const trimFormValues = (values: ModelPricingFormValues): ModelPricing => ({
  model_id: values.model_id.trim(),
  display_name: values.display_name.trim(),
  input_cost_per_million: values.input_cost_per_million.trim(),
  output_cost_per_million: values.output_cost_per_million.trim(),
  cache_read_cost_per_million: values.cache_read_cost_per_million.trim(),
  cache_creation_cost_per_million: values.cache_creation_cost_per_million.trim(),
});

const previewThreshold = (value: string): string | null => {
  const trimmedValue = value.trim();
  if (!/^\d+$/.test(trimmedValue)) {
    return null;
  }
  const parsed = Number(trimmedValue);
  return Number.isSafeInteger(parsed) && parsed > 0
    ? formatContextTierThreshold(parsed)
    : null;
};

const basePriceText = (value: unknown) => (typeof value === 'string' ? value.trim() : '');

const ModelPricingEditModal: React.FC<ModelPricingEditModalProps> = ({
  open,
  pricing,
  isNew,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();
  const [form] = Form.useForm<ModelPricingFormValues>();
  const [saving, setSaving] = React.useState(false);
  const [tierDrafts, setTierDrafts] = React.useState<ContextTierDraft[]>([]);
  const [tierErrors, setTierErrors] = React.useState<
    ModelPricingContextTierValidationError[]
  >([]);
  const [tierActionErrors, setTierActionErrors] = React.useState<Record<string, string>>({});
  const nextTierKeyRef = React.useRef(0);
  const nextTierKey = React.useCallback(() => `tier-${nextTierKeyRef.current++}`, []);

  const watchedInputCost = Form.useWatch('input_cost_per_million', form);
  const watchedOutputCost = Form.useWatch('output_cost_per_million', form);
  const watchedCacheReadCost = Form.useWatch('cache_read_cost_per_million', form);
  const watchedCacheCreationCost = Form.useWatch('cache_creation_cost_per_million', form);

  React.useEffect(() => {
    if (!open) {
      return;
    }
    form.resetFields();
    form.setFieldsValue(toFormValues(pricing ?? defaultPricing));
    const sortedTiers = [...(pricing?.context_tiers ?? [])].sort(
      (leftTier, rightTier) => leftTier.over_tokens - rightTier.over_tokens,
    );
    setTierDrafts(sortedTiers.map((tier) => createTierDraft(nextTierKey(), tier)));
    setTierErrors([]);
    setTierActionErrors({});
  }, [form, nextTierKey, open, pricing]);

  const validateCost = React.useCallback(
    (_: unknown, value?: string) => {
      const trimmedValue = typeof value === 'string' ? value.trim() : '';
      if (!trimmedValue || !costPattern.test(trimmedValue)) {
        return Promise.reject(new Error(t('gateway.page.pricing.invalidCost')));
      }
      return Promise.resolve();
    },
    [t],
  );

  const clearTierValidation = React.useCallback(() => {
    setTierErrors([]);
    setTierActionErrors({});
  }, []);

  const updateTierDraft = React.useCallback(
    (tierKey: string, patch: Partial<ContextTierDraft>) => {
      clearTierValidation();
      setTierDrafts((current) =>
        current.map((draft) => (draft.key === tierKey ? { ...draft, ...patch } : draft)),
      );
    },
    [clearTierValidation],
  );

  const updateTierPrice = React.useCallback(
    (tierKey: string, field: TierPriceField, value: string) => {
      clearTierValidation();
      setTierDrafts((current) =>
        current.map((draft) => (draft.key === tierKey ? { ...draft, [field]: value } : draft)),
      );
    },
    [clearTierValidation],
  );

  const handleAddTier = React.useCallback(() => {
    clearTierValidation();
    setTierDrafts((current) => [...current, createTierDraft(nextTierKey())]);
  }, [clearTierValidation, nextTierKey]);

  const handleRemoveTier = React.useCallback(
    (tierKey: string) => {
      clearTierValidation();
      setTierDrafts((current) => current.filter((draft) => draft.key !== tierKey));
    },
    [clearTierValidation],
  );

  const setTierActionError = React.useCallback((tierKey: string, message: string) => {
    setTierActionErrors((current) => ({ ...current, [tierKey]: message }));
  }, []);

  const clearTierActionError = React.useCallback((tierKey: string) => {
    setTierActionErrors((current) => {
      if (!current[tierKey]) {
        return current;
      }
      const nextErrors = { ...current };
      delete nextErrors[tierKey];
      return nextErrors;
    });
  }, []);

  const applyTierMultiplier = React.useCallback(
    (tierKey: string, rawMultiplier: string) => {
      const trimmedMultiplier = rawMultiplier.trim();
      if (!isNonNegativeDecimalString(trimmedMultiplier)) {
        setTierActionError(tierKey, t('gateway.page.pricing.multiplierInvalid'));
        return;
      }
      const baseValues = form.getFieldsValue([
        'input_cost_per_million',
        'output_cost_per_million',
        'cache_read_cost_per_million',
        'cache_creation_cost_per_million',
      ]);
      try {
        const convertedPrices = {
          input_cost_per_million: multiplyPriceString(
            baseValues.input_cost_per_million ?? '',
            trimmedMultiplier,
          ),
          output_cost_per_million: multiplyPriceString(
            baseValues.output_cost_per_million ?? '',
            trimmedMultiplier,
          ),
          cache_read_cost_per_million: multiplyPriceString(
            baseValues.cache_read_cost_per_million ?? '',
            trimmedMultiplier,
          ),
          cache_creation_cost_per_million: multiplyPriceString(
            baseValues.cache_creation_cost_per_million ?? '',
            trimmedMultiplier,
          ),
        };
        setTierErrors([]);
        clearTierActionError(tierKey);
        setTierDrafts((current) =>
          current.map((draft) =>
            draft.key === tierKey
              ? { ...draft, ...convertedPrices, multiplier: trimmedMultiplier }
              : draft,
          ),
        );
      } catch {
        setTierActionError(tierKey, t('gateway.page.pricing.multiplierBaseInvalid'));
      }
    },
    [clearTierActionError, form, setTierActionError, t],
  );

  const tierErrorMessage = React.useCallback(
    (error: ModelPricingContextTierValidationError) => {
      switch (error.code) {
        case 'invalid_threshold':
          return t('gateway.page.pricing.tierThresholdInvalid');
        case 'duplicate_threshold':
          return t('gateway.page.pricing.tierThresholdDuplicate');
        case 'missing_price':
          return t('gateway.page.pricing.tierPriceRequired');
        case 'invalid_price':
          return t('gateway.page.pricing.tierPriceInvalid');
      }
    },
    [t],
  );

  const handleSubmit = React.useCallback(async () => {
    let values: ModelPricingFormValues;
    try {
      values = await form.validateFields();
    } catch {
      return;
    }
    const normalizedTiers = normalizeModelPricingContextTiers(
      tierDrafts.map((draft) => ({
        over_tokens: draft.over_tokens,
        input_cost_per_million: draft.input_cost_per_million,
        output_cost_per_million: draft.output_cost_per_million,
        cache_read_cost_per_million: draft.cache_read_cost_per_million,
        cache_creation_cost_per_million: draft.cache_creation_cost_per_million,
      })),
    );
    if (!normalizedTiers.valid) {
      setTierErrors(normalizedTiers.errors);
      return;
    }
    const nextPricing = trimFormValues(values);
    setSaving(true);
    try {
      const savedPricing = await upsertModelPricing({
        ...nextPricing,
        model_id: isNew ? nextPricing.model_id : pricing?.model_id ?? nextPricing.model_id,
        context_tiers: normalizedTiers.tiers,
      });
      message.success(
        isNew
          ? t('gateway.page.pricing.pricingAdded')
          : t('gateway.page.pricing.pricingUpdated'),
      );
      onSaved(savedPricing);
      onClose();
    } catch (error) {
      message.error(
        t('gateway.page.pricing.saveModelFailed', {
          error: error instanceof Error ? error.message : String(error),
        }),
      );
    } finally {
      setSaving(false);
    }
  }, [form, isNew, onClose, onSaved, pricing?.model_id, t, tierDrafts]);

  const tierPriceFields: Array<{
    key: TierPriceField;
    label: string;
    baseValue: string;
  }> = [
    {
      key: 'input_cost_per_million',
      label: t('gateway.page.pricing.tableInput'),
      baseValue: basePriceText(watchedInputCost),
    },
    {
      key: 'output_cost_per_million',
      label: t('gateway.page.pricing.tableOutput'),
      baseValue: basePriceText(watchedOutputCost),
    },
    {
      key: 'cache_read_cost_per_million',
      label: t('gateway.page.pricing.tableCacheRead'),
      baseValue: basePriceText(watchedCacheReadCost),
    },
    {
      key: 'cache_creation_cost_per_million',
      label: t('gateway.page.pricing.tableCacheCreation'),
      baseValue: basePriceText(watchedCacheCreationCost),
    },
  ];

  return (
    <Modal
      open={open}
      title={
        isNew
          ? t('gateway.page.pricing.addPricing')
          : t('gateway.page.pricing.editPricing')
      }
      width={680}
      className={styles.editModal}
      onCancel={onClose}
      footer={[
        <Button key="cancel" onClick={onClose}>
          {t('common.cancel')}
        </Button>,
        <Button
          key="save"
          type="primary"
          icon={isNew ? <Plus size={14} /> : <Save size={14} />}
          loading={saving}
          onClick={() => void handleSubmit()}
        >
          {isNew ? t('common.add') : t('common.save')}
        </Button>,
      ]}
    >
      <Form
        form={form}
        layout="horizontal"
        labelCol={{ span: 8 }}
        wrapperCol={{ span: 16 }}
        className={styles.editForm}
      >
        <Form.Item
          name="model_id"
          label={t('gateway.page.pricing.modelId')}
          rules={[{ required: true, message: t('gateway.page.pricing.modelIdRequired') }]}
        >
          <Input
            disabled={!isNew}
            placeholder={t('gateway.page.pricing.modelIdPlaceholder')}
          />
        </Form.Item>
        <Form.Item
          name="display_name"
          label={t('gateway.page.pricing.displayName')}
          rules={[{ required: true, message: t('gateway.page.pricing.displayNameRequired') }]}
        >
          <Input placeholder={t('gateway.page.pricing.displayNamePlaceholder')} />
        </Form.Item>
        <Form.Item
          name="input_cost_per_million"
          label={t('gateway.page.pricing.inputCost')}
          rules={[{ validator: validateCost }]}
        >
          <Input inputMode="decimal" />
        </Form.Item>
        <Form.Item
          name="output_cost_per_million"
          label={t('gateway.page.pricing.outputCost')}
          rules={[{ validator: validateCost }]}
        >
          <Input inputMode="decimal" />
        </Form.Item>
        <Form.Item
          name="cache_read_cost_per_million"
          label={t('gateway.page.pricing.cacheReadCost')}
          rules={[{ validator: validateCost }]}
        >
          <Input inputMode="decimal" />
        </Form.Item>
        <Form.Item
          name="cache_creation_cost_per_million"
          label={t('gateway.page.pricing.cacheCreationCost')}
          rules={[{ validator: validateCost }]}
        >
          <Input inputMode="decimal" />
        </Form.Item>

        <div className={styles.tierSection}>
          <div className={styles.tierSectionHeader}>
            <div className={styles.tierSectionTitleGroup}>
              <h4>{t('gateway.page.pricing.tiersTitle')}</h4>
              <p>{t('gateway.page.pricing.tiersHint')}</p>
            </div>
            <Button
              icon={<Plus size={14} />}
              className={styles.addTierButton}
              onClick={handleAddTier}
            >
              {t('gateway.page.pricing.addTier')}
            </Button>
          </div>

          {tierErrors.length > 0 ? (
            <InlineNotice type="error" title={t('gateway.page.pricing.tiersInvalid')} />
          ) : null}

          {tierDrafts.length === 0 ? (
            <div className={styles.tierEmpty}>{t('gateway.page.pricing.tiersEmpty')}</div>
          ) : (
            <div className={styles.tierList}>
              {tierDrafts.map((draft, index) => {
                const rowErrors = tierErrors.filter((error) => error.index === index);
                const errorFieldSet = new Set(rowErrors.map((error) => error.field));
                const actionError = tierActionErrors[draft.key];
                const rowErrorMessages = Array.from(
                  new Set([
                    ...rowErrors.map((error) => tierErrorMessage(error)),
                    ...(actionError ? [actionError] : []),
                  ]),
                );
                const thresholdPreview = previewThreshold(draft.over_tokens);
                return (
                  <div key={draft.key} className={styles.tierCard}>
                    <div className={styles.tierHeaderRow}>
                      <div className={styles.tierThresholdGroup}>
                        <span className={styles.tierFieldLabel}>
                          {t('gateway.page.pricing.tierThreshold')}
                        </span>
                        <Input
                          size="small"
                          inputMode="numeric"
                          className={styles.tierThresholdInput}
                          status={errorFieldSet.has('over_tokens') ? 'error' : undefined}
                          value={draft.over_tokens}
                          placeholder={t('gateway.page.pricing.tierThresholdPlaceholder')}
                          onChange={(event) =>
                            updateTierDraft(draft.key, { over_tokens: event.target.value })
                          }
                        />
                        <div className={styles.thresholdQuickButtons}>
                          {QUICK_THRESHOLDS.map((threshold) => (
                            <button
                              key={threshold}
                              type="button"
                              className={styles.quickChip}
                              onClick={() =>
                                updateTierDraft(draft.key, { over_tokens: String(threshold) })
                              }
                            >
                              {formatContextTierThreshold(threshold).slice(1)}
                            </button>
                          ))}
                        </div>
                        {thresholdPreview ? (
                          <span className={styles.thresholdPreview}>{thresholdPreview}</span>
                        ) : null}
                      </div>
                      <button
                        type="button"
                        className={styles.tierRemoveButton}
                        aria-label={t('gateway.page.pricing.removeTier')}
                        title={t('gateway.page.pricing.removeTier')}
                        onClick={() => handleRemoveTier(draft.key)}
                      >
                        <Trash2 size={14} aria-hidden="true" />
                      </button>
                    </div>

                    <div
                      className={styles.tierMultiplierRow}
                      title={t('gateway.page.pricing.multiplierHint')}
                    >
                      <span className={styles.tierFieldLabel}>
                        {t('gateway.page.pricing.multiplierLabel')}
                      </span>
                      <Input
                        size="small"
                        inputMode="decimal"
                        className={styles.tierMultiplierInput}
                        value={draft.multiplier}
                        placeholder={t('gateway.page.pricing.multiplierPlaceholder')}
                        onChange={(event) =>
                          updateTierDraft(draft.key, { multiplier: event.target.value })
                        }
                        onPressEnter={() => applyTierMultiplier(draft.key, draft.multiplier)}
                      />
                      {QUICK_MULTIPLIERS.map((multiplier) => (
                        <button
                          key={multiplier}
                          type="button"
                          className={styles.quickChip}
                          onClick={() => applyTierMultiplier(draft.key, multiplier)}
                        >
                          {multiplier}x
                        </button>
                      ))}
                      <Button
                        className={styles.multiplierApplyButton}
                        onClick={() => applyTierMultiplier(draft.key, draft.multiplier)}
                      >
                        {t('gateway.page.pricing.multiplierApply')}
                      </Button>
                    </div>

                    <div className={styles.tierPriceGrid}>
                      {tierPriceFields.map((field) => (
                        <label key={field.key} className={styles.tierPriceField}>
                          <span className={styles.tierFieldLabel}>{field.label}</span>
                          <Input
                            size="small"
                            inputMode="decimal"
                            status={
                              errorFieldSet.has(field.key) || errorFieldSet.has('prices')
                                ? 'error'
                                : undefined
                            }
                            value={draft[field.key]}
                            placeholder={t('gateway.page.pricing.inheritedPlaceholder', {
                              value: field.baseValue || '-',
                            })}
                            onChange={(event) =>
                              updateTierPrice(draft.key, field.key, event.target.value)
                            }
                          />
                        </label>
                      ))}
                    </div>

                    {rowErrorMessages.length > 0 ? (
                      <div className={styles.tierRowError} role="alert">
                        {rowErrorMessages.map((message, messageIndex) => (
                          <span key={`${draft.key}-error-${messageIndex}`}>{message}</span>
                        ))}
                      </div>
                    ) : null}
                  </div>
                );
              })}
            </div>
          )}
        </div>
      </Form>
    </Modal>
  );
};

export default ModelPricingEditModal;
