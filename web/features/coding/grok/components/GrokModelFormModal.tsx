import React from 'react';
import {
  Modal,
  Form,
  Input,
  Select,
  Checkbox,
  Typography,
} from '@/ui';
import { useTranslation } from 'react-i18next';
import type { PresetModel } from '@/constants/presetModels';
import ImeSafeAutoComplete from '@/components/common/ImeSafeAutoComplete';
import {
  ModelPresetDropdown,
  ModelPresetTrigger,
  useModelPresetGroups,
} from '@/components/common/ModelPresetPicker';
import type { GrokApiFormat } from '@/types/grok';
import { CONTEXT_LIMIT_PRESETS } from '@/features/coding/shared/modelLimitPresets';
import {
  extractReasoningEffortsFromPresetVariants,
  getGrokPrimaryPresetNpmTypes,
  GROK_MODEL_REASONING_EFFORT_OPTIONS,
  pickDefaultReasoningEffort,
  type GrokModelFormValues,
} from '../utils/grokProviderModels';

import {
  MODEL_FORM_CHECKBOX_STYLES,
  MODEL_FORM_EXTRA_STYLE,
  MODEL_FORM_LAYOUT,
  MODEL_FORM_MODAL_WIDTH,
  MODEL_FORM_PAIR_STYLE,
} from '@/features/coding/shared/modelFormLayout';
import modelFormStyles from '../../shared/modelFormLayout.module.less';

const { Text } = Typography;

/** Limit inputs are stored as positive integers; empty or non-numeric text clears the field. */
const parsePositiveInteger = (value: string | number | undefined): number | undefined => {
  if (typeof value === 'number') {
    return Number.isInteger(value) && value > 0 ? value : undefined;
  }
  const text = (value ?? '').trim();
  if (!/^\d+$/.test(text)) {
    return undefined;
  }
  const parsed = Number.parseInt(text, 10);
  return parsed > 0 ? parsed : undefined;
};

interface GrokModelFormModalProps {
  open: boolean;
  isEdit: boolean;
  /** Channel API format used to pick primary preset groups (xAI + matching SDK). */
  apiFormat?: GrokApiFormat | string | null;
  initialValues?: Partial<GrokModelFormValues>;
  existingKeys?: string[];
  onCancel: () => void;
  onSubmit: (values: GrokModelFormValues) => void | Promise<void>;
}

/**
 * Grok model editor: reuses the OpenCode modal shell (preset strip + form layout)
 * but fields map to Grok Build catalog / config.toml semantics.
 *
 * Primary presets: xAI + the single OpenCode SDK group for the current channel
 * API type (Chat / Responses / Anthropic are distinct). Remaining SDKs stay
 * under "other presets". Selecting a preset parses its variants into
 * `reasoningEfforts` (all selected).
 */
const GrokModelFormModal: React.FC<GrokModelFormModalProps> = ({
  open,
  isEdit,
  apiFormat,
  initialValues,
  existingKeys = [],
  onCancel,
  onSubmit,
}) => {
  const { t } = useTranslation();
  const [form] = Form.useForm<GrokModelFormValues>();
  const [submitting, setSubmitting] = React.useState(false);
  const [presetsExpanded, setPresetsExpanded] = React.useState(false);
  const reasoningEfforts = Form.useWatch('reasoningEfforts', form) as string[] | undefined;
  const primaryNpmTypes = React.useMemo(
    () => getGrokPrimaryPresetNpmTypes(apiFormat),
    [apiFormat],
  );
  const presetGroups = useModelPresetGroups(primaryNpmTypes);

  React.useEffect(() => {
    if (!open) {
      setPresetsExpanded(false);
      return;
    }
    form.setFieldsValue({
      key: '',
      model: '',
      displayName: '',
      contextWindow: undefined,
      reasoningEfforts: [],
      reasoningEffort: undefined,
      supportsBackendSearch: false,
      ...initialValues,
    });
    setPresetsExpanded(false);
  }, [form, initialValues, open]);

  /**
   * Keep the default effort inside the selected list, but only on explicit user
   * edits. Cleaning this up from an effect races the open-time backfill: the
   * first render still sees an empty `reasoningEfforts` watch value and wipes
   * the restored default effort.
   */
  const handleReasoningEffortsChange = (efforts: string[] | undefined) => {
    const current = form.getFieldValue('reasoningEffort') as string | undefined;
    if (!efforts || efforts.length === 0) {
      if (current) {
        form.setFieldValue('reasoningEffort', undefined);
      }
      return;
    }
    if (current && !efforts.includes(current)) {
      form.setFieldValue('reasoningEffort', pickDefaultReasoningEffort(efforts));
    }
  };

  const applyPreset = (preset: PresetModel) => {
    // Parse every effort-like token from variants and select ALL of them.
    // Local key and upstream model id always stay the same value.
    const mergedEfforts = extractReasoningEffortsFromPresetVariants(preset.variants);
    const modelId = preset.id;
    const nextKey = isEdit
      ? (form.getFieldValue('model') as string) || modelId
      : modelId;

    form.setFieldsValue({
      key: nextKey,
      model: nextKey,
      displayName: preset.name || nextKey,
      contextWindow: preset.contextLimit,
      // Default: full multi-select of every parsed effort level.
      reasoningEfforts: mergedEfforts,
      reasoningEffort: pickDefaultReasoningEffort(mergedEfforts),
    });
    setPresetsExpanded(false);
  };

  const handleOk = async () => {
    try {
      const values = await form.validateFields();
      setSubmitting(true);
      const efforts = (values.reasoningEfforts || [])
        .map((effort) => effort.trim())
        .filter(Boolean);
      const effort = values.reasoningEffort?.trim();
      // Keep local catalog key identical to the upstream model id.
      const modelId = values.model.trim();
      await onSubmit({
        key: modelId,
        model: modelId,
        displayName: values.displayName?.trim() || modelId,
        contextWindow: values.contextWindow,
        reasoningEfforts: efforts,
        reasoningEffort: effort && efforts.includes(effort) ? effort : efforts[0],
        supportsBackendSearch: values.supportsBackendSearch === true,
      });
    } finally {
      setSubmitting(false);
    }
  };

  const previousModelId = (initialValues?.model || initialValues?.key || '').trim();

  return (
    <Modal
      open={open}
      title={isEdit ? t('grok.model.editTitle') : t('grok.model.addTitle')}
      onCancel={onCancel}
      onOk={() => void handleOk()}
      confirmLoading={submitting}
      destroyOnHidden
      width={MODEL_FORM_MODAL_WIDTH}
      okText={t('common.save')}
      cancelText={t('common.cancel')}
    >
      <Form
        form={form}
        layout={MODEL_FORM_LAYOUT}
        classNames={{ label: modelFormStyles.label }}
        styles={{ extra: MODEL_FORM_EXTRA_STYLE }}
        style={{ marginTop: 24 }}
      >
        <Form.Item label={t('grok.model.upstreamId')} required>
          <div style={{ display: 'flex', alignItems: 'center', gap: 12 }}>
            <Form.Item
              name="model"
              noStyle
              rules={[
                { required: true, message: t('common.error') },
                {
                  validator: async (_, value: string) => {
                    const modelId = value?.trim();
                    if (!modelId) {
                      return;
                    }
                    if (modelId.includes('[') || modelId.includes(']')) {
                      throw new Error(t('grok.model.invalidKey'));
                    }
                    // New model, or rename: reject colliding ids in the channel catalog.
                    if (existingKeys.includes(modelId) && modelId !== previousModelId) {
                      throw new Error(t('grok.model.duplicateKey'));
                    }
                  },
                },
              ]}
            >
              <Input
                placeholder="grok-4.5"
                style={{ flex: 1 }}
                onChange={(event) => {
                  // Keep hidden key field in sync so legacy readers still see key===model.
                  const modelId = event.target.value.trim();
                  form.setFieldValue('key', modelId);
                }}
                onBlur={(event) => {
                  const modelId = event.target.value.trim();
                  if (!form.getFieldValue('displayName')) {
                    form.setFieldValue('displayName', modelId);
                  }
                }}
              />
            </Form.Item>
            {/* Hidden key always mirrors model id (Grok local key === upstream id). */}
            <Form.Item name="key" hidden>
              <Input />
            </Form.Item>
            <ModelPresetTrigger
              expanded={presetsExpanded}
              onToggle={() => setPresetsExpanded((prev) => !prev)}
              visible={presetGroups.hasAny}
              label={t('grok.model.selectPreset')}
            />
          </div>
          <Text type="secondary" style={{ fontSize: 12 }}>
            {t('grok.model.upstreamIdSameAsKeyHint')}
          </Text>
        </Form.Item>

        <ModelPresetDropdown
          expanded={presetsExpanded}
          primaryPresets={presetGroups.primaryPresets}
          otherPresets={presetGroups.otherPresets}
          preferredNpm={presetGroups.preferredNpm}
          onSelect={applyPreset}
          otherPresetsLabel={t('grok.model.otherPresets')}
        />

        <Form.Item name="displayName" label={t('grok.model.displayName')}>
          <Input placeholder={t('grok.model.displayNamePlaceholder')} />
        </Form.Item>

        <Form.Item
          name="contextWindow"
          label={t('grok.model.contextWindow')}
          getValueFromEvent={parsePositiveInteger}
          rules={[
            {
              validator: (_: unknown, value: unknown) => {
                if (value && !/^\d+$/.test(String(value))) {
                  return Promise.reject(new Error(t('settings.model.invalidNumber')));
                }
                return Promise.resolve();
              },
            },
          ]}
        >
          <ImeSafeAutoComplete
            options={CONTEXT_LIMIT_PRESETS}
            placeholder="256000"
            style={{ width: '100%' }}
            filterOption={(inputValue, option) =>
              (option?.label.toLowerCase().includes(inputValue.toLowerCase())
                || option?.value.includes(inputValue)) ?? false
            }
          />
        </Form.Item>

        {/* The supported efforts and the default one are the same setting read
            two ways — the default is a member of the list — so they share a
            row (see `MODEL_FORM_PAIR_STYLE`). */}
        <div style={MODEL_FORM_PAIR_STYLE}>
          <Form.Item
            name="reasoningEfforts"
            label={t('grok.model.reasoningEfforts')}
            extra={<Text type="secondary" style={{ fontSize: 12 }}>{t('grok.model.reasoningEffortsHint')}</Text>}
          >
            <Select
              mode="multiple"
              allowClear
              placeholder={t('grok.model.reasoningEffortsPlaceholder')}
              options={GROK_MODEL_REASONING_EFFORT_OPTIONS.map((value) => ({
                value,
                label: value,
              }))}
              onChange={handleReasoningEffortsChange}
            />
          </Form.Item>

          <Form.Item
            name="reasoningEffort"
            label={t('grok.model.reasoningEffortDefault')}
            extra={<Text type="secondary" style={{ fontSize: 12 }}>{t('grok.model.reasoningEffortDefaultHint')}</Text>}
          >
            <Select
              allowClear
              placeholder={t('grok.model.reasoningEffortDefaultPlaceholder')}
              options={(reasoningEfforts || []).map((value) => ({
                value,
                label: value,
              }))}
              disabled={!reasoningEfforts || reasoningEfforts.length === 0}
            />
          </Form.Item>
        </div>

        {/* No `wrapperCol` offset: it was a horizontal-layout way of lining the
            checkbox up under the label column, and under `layout="vertical"`
            there is no column — it only indented and narrowed the control. */}
        <Form.Item name="supportsBackendSearch" valuePropName="checked">
          <Checkbox styles={MODEL_FORM_CHECKBOX_STYLES}>{t('grok.model.supportsBackendSearch')}</Checkbox>
        </Form.Item>
      </Form>
    </Modal>
  );
};

export default GrokModelFormModal;
