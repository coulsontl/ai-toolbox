import React from 'react';
import {
  Checkbox,
  Form,
  Input,
  InputNumber,
  Modal,
  Select,
  Tag,
  Typography,
  type FormInstance,
} from '@/ui';
import { useTranslation } from 'react-i18next';
import ImeSafeAutoComplete from '@/components/common/ImeSafeAutoComplete';
import ModelPresetSearchPanel from '@/components/common/ModelPresetSearchPanel';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import {
  PRESET_MODELS,
  getPresetModelsVersion,
  subscribePresetModels,
  type PresetModel,
} from '@/constants/presetModels';
import type {
  WorkbuddyFamilyModelInput,
  WorkbuddyFamilyProviderView,
} from '@/types/workbuddyFamily';
import {
  MODELS_JSON_PRESET_NPM,
  MODELS_JSON_REASONING_EFFORTS,
  presetToModelsJsonFields,
} from './modelsJsonPresetFields';

import {
  MODEL_FORM_CHECKBOX_STYLES,
  MODEL_FORM_CHIP_ROW_STYLE,
  MODEL_FORM_EXTRA_STYLE,
  MODEL_FORM_GROUP_LABEL_STYLE,
  MODEL_FORM_TRIPLE_STYLE,
} from '@/features/coding/shared/modelFormLayout';
import {
  CONTEXT_LIMIT_PRESETS,
  OUTPUT_LIMIT_PRESETS,
} from '@/features/coding/shared/modelLimitPresets';
const { Text } = Typography;

const MODEL_FORM_LABEL_COL = { flex: '120px' };
const MODEL_FORM_WRAPPER_COL = { flex: 'auto' };

interface Props {
  open: boolean;
  editing: boolean;
  form: FormInstance<WorkbuddyFamilyModelInput>;
  /** The channel the entry belongs to; `null` while adding a brand-new one. */
  channel: WorkbuddyFamilyProviderView | null;
  onCancel: () => void;
  onSubmit: (values: WorkbuddyFamilyModelInput) => Promise<void>;
}

/**
 * One model entry of a `models.json` channel.
 *
 * The endpoint and API key live on every entry (the file has no channel
 * object), so they are duplicated here rather than lifted into a shared
 * header — editing a model is also how a channel's endpoint is corrected.
 *
 * `useCustomProtocol` skips the product's URL normalization, so its hint sits
 * directly under the switch instead of in a page-level note.
 *
 * The 「选择预设模型」 picker beside the id field is SOP §4.2.4's
 * "most important capability, do not omit": a models.dev preset fills the name,
 * both limits and the capability switches in one click instead of leaving the
 * user to look up a dozen values. Two of its rules apply here — the id stays
 * editable only when adding (an edit that changed the id would orphan the row),
 * and selecting a preset while editing updates everything *except* the id.
 */
const ModelsJsonModelModal: React.FC<Props> = ({
  open,
  editing,
  form,
  channel,
  onCancel,
  onSubmit,
}) => {
  const { t } = useTranslation();
  const [saving, setSaving] = React.useState(false);
  const [presetsExpanded, setPresetsExpanded] = React.useState(false);
  // `preserve: true` reads the whole form store, including fields that are not
  // mounted yet. The page fills the form before opening the modal, and without
  // it the watch can stay `undefined` when `setFieldsValue()` notifies before
  // the `Form.Item`s register — the supported list then looks empty and the
  // default effort is displayed as a blank select.
  const supportsReasoning = Form.useWatch('supportsReasoning', { form, preserve: true });
  const watchedSupportedEfforts = Form.useWatch('supportedEfforts', { form, preserve: true });
  const supportedEfforts = React.useMemo(
    () => (Array.isArray(watchedSupportedEfforts) ? watchedSupportedEfforts as string[] : []),
    [watchedSupportedEfforts],
  );
  const reasoningEffortOptions = React.useMemo(
    () =>
      MODELS_JSON_REASONING_EFFORTS.map((effort) => ({
        value: effort,
        label: t(`workbuddy.model.effort.${effort}`),
      })),
    [t],
  );
  // A default outside the supported list cannot be honored. Keep the dropdown
  // scoped to the selected levels; the list's onChange (and preset selection)
  // clears a stale value. No effect here: `useWatch` lags one render on open,
  // and an effect would clear a valid default before it is displayed.
  const defaultEffortOptions = React.useMemo(
    () =>
      reasoningEffortOptions.filter((option) => supportedEfforts.includes(option.value)),
    [reasoningEffortOptions, supportedEfforts],
  );
  const presetModelsVersion = React.useSyncExternalStore(
    subscribePresetModels,
    getPresetModelsVersion,
    getPresetModelsVersion,
  );

  /**
   * Every preset the catalogue knows, deduped by id.
   *
   * All `models.json` entries are OpenAI-compatible (the file stores a `url`,
   * not a protocol), so that group is listed first — but entries from the other
   * groups stay reachable rather than being hidden, because a `useCustomProtocol`
   * entry may legitimately point at a differently shaped endpoint.
   */
  const presetModels = React.useMemo(() => {
    const seen = new Set<string>();
    const result: PresetModel[] = [];
    const pushUnique = (preset: PresetModel) => {
      const id = preset.id?.trim();
      if (!id || seen.has(id)) {
        return;
      }
      seen.add(id);
      result.push(preset);
    };
    (PRESET_MODELS[MODELS_JSON_PRESET_NPM] || []).forEach(pushUnique);
    Object.entries(PRESET_MODELS).forEach(([npmKey, models]) => {
      if (npmKey === MODELS_JSON_PRESET_NPM) {
        return;
      }
      models.forEach(pushUnique);
    });
    return result;
    // The version bump is the only signal that the catalogue was (re)loaded.
  }, [presetModelsVersion]);

  React.useEffect(() => {
    if (!open) {
      setPresetsExpanded(false);
    }
  }, [open]);

  /** Fills the form from a preset; the id is left alone while editing. */
  const handlePresetSelect = (preset: PresetModel) => {
    const presetFields = presetToModelsJsonFields(preset);
    const nextSupportedEfforts = presetFields.supportedEfforts;
    const currentDefaultEffort = form.getFieldValue('defaultEffort');
    const defaultEffortIsStale = Array.isArray(nextSupportedEfforts)
      && currentDefaultEffort
      && !nextSupportedEfforts.includes(currentDefaultEffort);
    form.setFieldsValue({
      ...(editing ? {} : { id: preset.id }),
      ...presetFields,
      ...(defaultEffortIsStale ? { defaultEffort: undefined } : {}),
    });
  };

  const handleOk = async () => {
    const values = await form.validateFields();
    setSaving(true);
    try {
      await onSubmit(values);
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      open={open}
      title={editing ? t('workbuddy.editModel') : t('workbuddy.addModel')}
      onCancel={onCancel}
      onOk={() => {
        void handleOk();
      }}
      // The cancel button must stay clickable while saving: antd's `loading`
      // on okButtonProps also locks cancel, so the spinner lives in the body.
      okButtonProps={{ disabled: saving }}
      width={STANDARD_FORM_MODAL_WIDTH}
      destroyOnHidden
    >
      <Form
        form={form}
        layout="horizontal"
        labelCol={MODEL_FORM_LABEL_COL}
        wrapperCol={MODEL_FORM_WRAPPER_COL}
        styles={{ extra: MODEL_FORM_EXTRA_STYLE }}
      >
        {/*
          `previousId` must be a registered field, not just a value parked on the
          form: `validateFields()` collects only registered names and drops the
          rest, so the rename hint would silently never reach the backend and an
          ID edit became "add a second row".
        */}
        <Form.Item name="previousId" hidden noStyle>
          <Input />
        </Form.Item>
        <Form.Item label={t('workbuddy.model.id')} required>
          <div style={{ display: 'flex', alignItems: 'center', gap: 12 }}>
            <Form.Item
              name="id"
              noStyle
              rules={[{ required: true, message: t('common.required') }]}
            >
              <Input placeholder="gpt-4.1" disabled={editing} style={{ flex: 1 }} />
            </Form.Item>
            {presetModels.length > 0 && (
              <a
                style={{
                  flexShrink: 0,
                  fontSize: 12,
                  fontWeight: 500,
                  color: 'var(--ant-color-text-secondary)',
                  cursor: 'pointer',
                  userSelect: 'none',
                  whiteSpace: 'nowrap',
                }}
                onClick={() => setPresetsExpanded(!presetsExpanded)}
              >
                {t('common.model.selectPreset')}
                {presetsExpanded ? ' ▴' : ' ▾'}
              </a>
            )}
          </div>
        </Form.Item>

        {presetsExpanded && presetModels.length > 0 && (
          <Form.Item style={{ marginTop: -8 }}>
            <ModelPresetSearchPanel
              preferredNpm={MODELS_JSON_PRESET_NPM}
              onSelect={handlePresetSelect}
            >
              {/* Capped and scrollable: the catalogue is over 100 entries, and
                  letting it run the full height pushed every other field below
                  the fold — the dialog looked like a preset browser with a form
                  attached. */}
              <div
                style={{
                  display: 'flex',
                  flexWrap: 'wrap',
                  gap: 8,
                  maxHeight: 168,
                  overflowY: 'auto',
                  paddingRight: 4,
                }}
              >
                {presetModels.map((preset) => (
                  <Tag
                    key={preset.id}
                    style={{ cursor: 'pointer', transition: 'all 0.2s', marginInlineEnd: 0 }}
                    onClick={() => handlePresetSelect(preset)}
                  >
                    {preset.name}
                  </Tag>
                ))}
              </div>
            </ModelPresetSearchPanel>
          </Form.Item>
        )}
        <Form.Item name="name" label={t('workbuddy.model.name')}>
          <Input />
        </Form.Item>
        <Form.Item name="vendor" label={t('workbuddy.model.vendor')}>
          <Input />
        </Form.Item>
        <Form.Item
          name="baseUrl"
          label={t('workbuddy.model.baseUrl')}
          rules={[{ required: true, message: t('common.required') }]}
          extra={channel
            ? t('workbuddy.model.baseUrlChannelHint')
            : undefined}
        >
          <Input placeholder="https://api.example.com/v1" />
        </Form.Item>
        <Form.Item name="apiKey" label={t('workbuddy.model.apiKey')}>
          {/* `Input.Password` ships its own show/hide toggle in antd 6. */}
          <Input.Password />
        </Form.Item>
        {/* One row: three numbers that describe the same thing (how big the
            model is, how hot it runs). Stacked they were three full-width rows
            of six digits each.

            The two limits are `AutoComplete`s over the common values, the same
            control the shared `ModelFormModal` uses: the dropdown offers 128K,
            1M and friends while the box still accepts any number a provider
            happens to use. */}
        <div style={MODEL_FORM_TRIPLE_STYLE}>
          <Form.Item
            name="maxInputTokens"
            label={t('workbuddy.model.maxInputTokens')}
            getValueFromEvent={(value) => {
              const parsed = parseInt(value, 10);
              return Number.isNaN(parsed) ? undefined : parsed;
            }}
          >
            <ImeSafeAutoComplete
              options={CONTEXT_LIMIT_PRESETS}
              style={{ width: '100%' }}
              filterOption={(inputValue, option) =>
                (option?.label.toLowerCase().includes(inputValue.toLowerCase())
                  || option?.value.includes(inputValue)) ?? false
              }
            />
          </Form.Item>
          <Form.Item
            name="maxOutputTokens"
            label={t('workbuddy.model.maxOutputTokens')}
            getValueFromEvent={(value) => {
              const parsed = parseInt(value, 10);
              return Number.isNaN(parsed) ? undefined : parsed;
            }}
          >
            <ImeSafeAutoComplete
              options={OUTPUT_LIMIT_PRESETS}
              style={{ width: '100%' }}
              filterOption={(inputValue, option) =>
                (option?.label.toLowerCase().includes(inputValue.toLowerCase())
                  || option?.value.includes(inputValue)) ?? false
              }
            />
          </Form.Item>
          <Form.Item name="temperature" label={t('workbuddy.model.temperature')}>
            <InputNumber min={0} max={2} step={0.1} style={{ width: '100%' }} />
          </Form.Item>
        </div>

        {/* Five booleans, one caption, one wrapping row. Each on its own
            Form.Item spent a label line plus a control line per bit — ten rows
            for five switches. */}
        <Form.Item label={<span style={MODEL_FORM_GROUP_LABEL_STYLE}>{t('workbuddy.model.capabilities')}</span>}>
          <div style={MODEL_FORM_CHIP_ROW_STYLE}>
            <Form.Item name="supportsToolCall" valuePropName="checked" noStyle>
              <Checkbox styles={MODEL_FORM_CHECKBOX_STYLES}>{t('workbuddy.model.supportsToolCall')}</Checkbox>
            </Form.Item>
            <Form.Item name="supportsImages" valuePropName="checked" noStyle>
              <Checkbox styles={MODEL_FORM_CHECKBOX_STYLES}>{t('workbuddy.model.supportsImages')}</Checkbox>
            </Form.Item>
            <Form.Item name="supportsReasoning" valuePropName="checked" noStyle>
              <Checkbox styles={MODEL_FORM_CHECKBOX_STYLES}>{t('workbuddy.model.supportsReasoning')}</Checkbox>
            </Form.Item>
            <Form.Item name="onlyReasoning" valuePropName="checked" noStyle>
              <Checkbox styles={MODEL_FORM_CHECKBOX_STYLES}>{t('workbuddy.model.onlyReasoning')}</Checkbox>
            </Form.Item>
            <Form.Item name="useCustomProtocol" valuePropName="checked" noStyle>
              <Checkbox styles={MODEL_FORM_CHECKBOX_STYLES}>{t('workbuddy.model.useCustomProtocol')}</Checkbox>
            </Form.Item>
          </div>
          {/* The note explains one switch in the row above, so it belongs
              *inside* this item, directly under the row it describes
              (user-directed, 2026-11-01: 「这个提示是哪个选项的我也不知道」, then
              「中间空的有点大」).

              It used to be its own `Form.Item`, which cost 25px of air between
              the row and the sentence: a sibling item brings antd's 24px
              `itemMarginBottom` plus a 32px minimum control height, and the
              `marginTop: -12` meant to claw that back only removed half of it.
              As part of the control it inherits the row's own spacing (8px) and
              cannot drift apart from the group it annotates. */}
          <Text type="secondary" style={{ display: 'block', fontSize: 12, marginTop: 8 }}>
            {t('workbuddy.model.useCustomProtocolHint')}
          </Text>
        </Form.Item>

        {/* WorkBuddy only shows an effort menu when the entry carries
            `reasoning.supportedEfforts`; `supportsReasoning` alone yields the
            on/off thinking toggle. The section is hidden while the switch is
            off, and the backend clears `reasoning` on save in that state. */}
        {supportsReasoning && (
          <Form.Item
            label={(
              <span style={MODEL_FORM_GROUP_LABEL_STYLE}>
                {t('workbuddy.model.reasoningGroup')}
              </span>
            )}
            extra={t('workbuddy.model.reasoningGroupHint')}
          >
            <div
              style={{
                display: 'grid',
                gridTemplateColumns: 'minmax(0, 1fr) minmax(0, 1fr)',
                gap: 12,
              }}
            >
              <Form.Item
                name="supportedEfforts"
                label={t('workbuddy.model.supportedEfforts')}
                style={{ gridColumn: '1 / -1', marginBottom: 0 }}
              >
                <Select
                  mode="multiple"
                  allowClear
                  options={reasoningEffortOptions}
                  placeholder={t('workbuddy.model.supportedEffortsPlaceholder')}
                  onChange={(nextEfforts: string[]) => {
                    const currentDefaultEffort = form.getFieldValue('defaultEffort');
                    if (currentDefaultEffort && !nextEfforts.includes(currentDefaultEffort)) {
                      form.setFieldValue('defaultEffort', undefined);
                    }
                  }}
                />
              </Form.Item>
              <Form.Item
                name="defaultEffort"
                label={t('workbuddy.model.defaultEffort')}
                style={{ marginBottom: 0 }}
              >
                <Select
                  allowClear
                  disabled={defaultEffortOptions.length === 0}
                  options={defaultEffortOptions}
                  placeholder={t('workbuddy.model.defaultEffortPlaceholder')}
                />
              </Form.Item>
              {/* Own row rather than beside the default-effort select: the
                  label and checkbox caption otherwise compete with that select
                  in the same half-width column. */}
              <Form.Item
                name="canDisableThinking"
                valuePropName="checked"
                label={t('workbuddy.model.canDisableThinking')}
                style={{ gridColumn: '1 / -1', marginBottom: 0 }}
              >
                <Checkbox styles={MODEL_FORM_CHECKBOX_STYLES}>
                  {t('workbuddy.model.canDisableThinkingHint')}
                </Checkbox>
              </Form.Item>
            </div>
          </Form.Item>
        )}
      </Form>
    </Modal>
  );
};

export default ModelsJsonModelModal;
