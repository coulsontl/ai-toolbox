import React from 'react';
import {
  Form,
  Input,
  Modal,
  Select,
  Typography,
  message,
} from '@/ui';
import { FileTextOutlined } from '@ant-design/icons';
import { Settings2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import JsonEditor from '@/components/common/JsonEditor';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import ProviderChannelPresetRow from '@/features/coding/shared/providerConfig/ProviderChannelPresetRow';
import ProviderConfigCollapse from '@/features/coding/shared/providerConfig/ProviderConfigCollapse';
import ProviderFormSections from '@/features/coding/shared/providerConfig/ProviderFormSections';
import {
  buildUniquePresetProviderKey,
  collectChannelPresetModels,
  resolveChannelPresetSelection,
  type ChannelPresetModelSeed,
} from '@/features/coding/shared/providerConfig/providerChannelPresets';
import { normalizeGatewayApiFormat } from '@/features/coding/shared/gateway/providerProtocol';
import {
  CUSTOM_PROVIDER_ENDPOINT_KEY,
  type GatewayProviderEndpointProfile,
} from '@/features/coding/shared/gateway/providerProfiles';
import type { HermesRuntimeProviderView } from '@/types/hermes';
import {
  asRecord,
  getStringField,
  isRecordEmpty,
  setOptionalStringField,
} from '../utils/hermesUtils';

const { Text } = Typography;

const HERMES_API_MODE_OPTIONS = [
  'anthropic',
  'openai',
  'openai-completions',
  'openai-responses',
  'google',
  'gemini',
  'custom',
].map((value) => ({ value, label: value }));

/** Map a shared gateway preset protocol onto Hermes' `api_mode` values. */
const HERMES_API_MODE_BY_GATEWAY_FORMAT: Record<string, string> = {
  openai_chat: 'openai-completions',
  openai_responses: 'openai-responses',
  anthropic_messages: 'anthropic',
};

const hermesApiModeForGatewayFormat = (apiFormat?: string | null): string | undefined => {
  const normalized = normalizeGatewayApiFormat(apiFormat);
  return normalized ? HERMES_API_MODE_BY_GATEWAY_FORMAT[normalized] : undefined;
};

/** Built-in channel endpoints are offered only when Hermes can speak their protocol. */
const isHermesSupportedPresetEndpoint = (endpoint: GatewayProviderEndpointProfile): boolean =>
  Boolean(hermesApiModeForGatewayFormat(endpoint.apiFormat));

/** The form's own fields; the JSON block lives outside `Form`. */
export interface HermesProviderFormValues {
  providerKey: string;
  providerDisplayName?: string;
  apiMode?: string;
  baseUrl?: string;
  providerApiKey?: string;
}

export interface HermesProviderDraft {
  values: HermesProviderFormValues;
  /** Full provider config written to config.yaml (form fields merged into the JSON). */
  provider: Record<string, unknown>;
  /** Model seeds staged from a built-in channel preset for a new provider. */
  presetModels?: ChannelPresetModelSeed[];
}

interface HermesProviderFormModalProps {
  open: boolean;
  /** The provider being edited; absent while adding (or copying). */
  provider?: HermesRuntimeProviderView;
  /** Pre-fills from the source provider, saves as a new key. */
  copy?: boolean;
  /** Existing provider keys, used to pick a non-colliding preset key on add. */
  existingProviderKeys?: string[];
  saving?: boolean;
  onCancel: () => void;
  onSubmit: (draft: HermesProviderDraft) => void;
}

// Same label/wrapper split as every other provider form: labels sit in a left
// column rather than above the field.
const labelColFor = (language: string) => ({ span: language === 'zh-CN' ? 4 : 6 });
const wrapperCol = { span: 20 };

/**
 * Hermes provider editor, in the shared horizontal form shape.
 *
 * The top row pairs the built-in channel preset with the `api_mode` select:
 * picking a channel fills `apiMode`, Base URL and display name, and on add
 * also stages a non-colliding key plus the channel's recommended models. The
 * JSON block in advanced settings remains the source of truth for everything
 * the form does not own.
 */
const HermesProviderFormModal: React.FC<HermesProviderFormModalProps> = ({
  open,
  provider,
  copy = false,
  existingProviderKeys,
  saving = false,
  onCancel,
  onSubmit,
}) => {
  const { t, i18n } = useTranslation();
  const [form] = Form.useForm<HermesProviderFormValues>();
  const [providerJson, setProviderJson] = React.useState<Record<string, unknown>>({});
  const [providerJsonValid, setProviderJsonValid] = React.useState(true);
  const [advancedExpanded, setAdvancedExpanded] = React.useState(false);
  const [channelKey, setChannelKey] = React.useState<string>(CUSTOM_PROVIDER_ENDPOINT_KEY);
  const [presetModels, setPresetModels] = React.useState<ChannelPresetModelSeed[]>([]);
  /** Last display name this session auto-filled from a channel preset. */
  const autoFilledNameRef = React.useRef('');
  /** Last provider key this session auto-filled from a channel preset. */
  const autoFilledKeyRef = React.useRef('');
  const isCustomChannel = channelKey === CUSTOM_PROVIDER_ENDPOINT_KEY;

  React.useEffect(() => {
    if (!open) {
      return;
    }
    const sourceProvider = provider;
    const nextProviderJson = sourceProvider?.provider
      ? asRecord(sourceProvider.provider)
      : {};
    setProviderJson(nextProviderJson);
    setProviderJsonValid(true);
    setAdvancedExpanded(false);
    setChannelKey(CUSTOM_PROVIDER_ENDPOINT_KEY);
    setPresetModels([]);
    autoFilledNameRef.current = '';
    autoFilledKeyRef.current = '';
    form.setFieldsValue({
      // The key is the identity: edits lock it, copies pre-fill it with a
      // `_copy` suffix and leave it editable, so the save lands as a new entry.
      providerKey: copy && sourceProvider
        ? `${sourceProvider.providerKey}_copy`
        : sourceProvider?.providerKey,
      apiMode: sourceProvider
        ? (sourceProvider.apiMode || getStringField(nextProviderJson, 'api_mode') || undefined)
        : 'openai-completions',
      baseUrl: getStringField(nextProviderJson, 'base_url')
        || getStringField(nextProviderJson, 'baseUrl'),
      providerApiKey: getStringField(nextProviderJson, 'api_key')
        || getStringField(nextProviderJson, 'apiKey'),
      providerDisplayName: getStringField(nextProviderJson, 'display_name')
        || sourceProvider?.displayName,
    });
  }, [open, provider, copy, form]);

  const handleChannelPresetChange = (selectionKey: string) => {
    setChannelKey(selectionKey);
    if (selectionKey === CUSTOM_PROVIDER_ENDPOINT_KEY) {
      setPresetModels([]);
      return;
    }
    const selection = resolveChannelPresetSelection(selectionKey);
    if (selection.isCustom || !selection.endpoint || !selection.profile) {
      setChannelKey(CUSTOM_PROVIDER_ENDPOINT_KEY);
      setPresetModels([]);
      return;
    }
    const { endpoint, profile } = selection;
    form.setFieldsValue({
      apiMode: hermesApiModeForGatewayFormat(endpoint.apiFormat),
      baseUrl: endpoint.baseUrl,
    });
    // Fill the display name only while it is empty or still holds the previous
    // auto-filled preset label; a user-typed name is never overwritten.
    const currentDisplayName = String(form.getFieldValue('providerDisplayName') ?? '').trim();
    if (!currentDisplayName || currentDisplayName === autoFilledNameRef.current) {
      form.setFieldsValue({ providerDisplayName: profile.label });
      autoFilledNameRef.current = profile.label;
    }
    if (provider) {
      return;
    }
    // On add, pick a key that collides with neither an existing route nor a
    // previously auto-filled one, while preserving a user-typed custom key.
    const currentKey = String(form.getFieldValue('providerKey') ?? '').trim();
    if (!currentKey || currentKey === autoFilledKeyRef.current) {
      const nextKey = buildUniquePresetProviderKey(
        endpoint.configProviderId || profile.id,
        endpoint.id,
        existingProviderKeys ?? [],
      );
      form.setFieldsValue({ providerKey: nextKey });
      autoFilledKeyRef.current = nextKey;
    }
    setPresetModels(collectChannelPresetModels(endpoint, profile).models);
  };

  const handleSubmit = async () => {
    if (!providerJsonValid) {
      message.error(t('hermes.invalidJson', { defaultValue: 'Invalid JSON.' }));
      return;
    }
    let values: HermesProviderFormValues;
    try {
      values = await form.validateFields();
    } catch {
      // antd renders the field errors itself.
      return;
    }
    const providerKey = values.providerKey?.trim();
    if (!providerKey) {
      message.error(t('hermes.provider.providerKeyRequired', { defaultValue: '请输入供应商 Key' }));
      return;
    }
    const nextProviderJson = { ...providerJson };
    setOptionalStringField(nextProviderJson, 'api_mode', values.apiMode);
    setOptionalStringField(nextProviderJson, 'base_url', values.baseUrl);
    setOptionalStringField(nextProviderJson, 'api_key', values.providerApiKey);
    setOptionalStringField(nextProviderJson, 'display_name', values.providerDisplayName);
    onSubmit({
      values,
      provider: nextProviderJson,
      presetModels: !provider && presetModels.length > 0 ? presetModels : undefined,
    });
  };

  return (
    <Modal
      title={provider && !copy
        ? t('hermes.provider.editSupplierTitle', { defaultValue: '编辑供应商', name: provider.displayName })
        : t('hermes.provider.addSupplierTitle', { defaultValue: '添加供应商' })}
      open={open}
      width={STANDARD_FORM_MODAL_WIDTH}
      confirmLoading={saving}
      okText={t('common.save')}
      cancelText={t('common.cancel')}
      onCancel={onCancel}
      onOk={() => void handleSubmit()}
      destroyOnHidden
    >
      <Form
        form={form}
        layout="horizontal"
        labelCol={labelColFor(i18n.language)}
        wrapperCol={wrapperCol}
      >
        <ProviderChannelPresetRow
          value={channelKey}
          onChange={handleChannelPresetChange}
          filterEndpoint={isHermesSupportedPresetEndpoint}
          protocolControl={(
            <Form.Item name="apiMode" noStyle>
              <Select
                allowClear
                showSearch
                options={HERMES_API_MODE_OPTIONS}
                disabled={!isCustomChannel}
                placeholder={t('hermes.provider.apiModePlaceholder', { defaultValue: 'anthropic / openai / ...' })}
              />
            </Form.Item>
          )}
        />
        <Form.Item
          label={t('hermes.provider.providerKey', { defaultValue: '供应商 Key' })}
          name="providerKey"
          rules={[{
            required: true,
            message: t('hermes.provider.providerKeyRequired', { defaultValue: '请输入供应商 Key' }),
          }]}
        >
          <Input
            // Editing keeps the key; copying starts a new entry, so its key
            // stays editable — only the source key is locked.
            disabled={Boolean(provider) && !copy}
            placeholder={t('hermes.provider.providerKeyPlaceholder', { defaultValue: '如 anthropic' })}
          />
        </Form.Item>
        <Form.Item
          label={t('hermes.provider.displayName', { defaultValue: '显示名称' })}
          name="providerDisplayName"
        >
          <Input
            placeholder={t('hermes.provider.displayNamePlaceholder', { defaultValue: '供应商显示名称' })}
          />
        </Form.Item>
        <Form.Item
          label={t('hermes.provider.baseUrl', { defaultValue: 'Base URL' })}
          name="baseUrl"
        >
          <Input placeholder="https://api.anthropic.com" />
        </Form.Item>
        <Form.Item
          label={t('hermes.provider.apiKey', { defaultValue: 'API key' })}
          name="providerApiKey"
        >
          <Input.Password autoComplete="off" />
        </Form.Item>

        <ProviderFormSections
          editable
          showBilling={false}
          showCustomHeaders={false}
          showModelRewrites={false}
          showModelServiceTiers={false}
          showNotes={false}
          notesResetKey="hermes-provider-form-notes"
          advancedSettings={(
            <Form.Item wrapperCol={{ span: 24 }}>
              <ProviderConfigCollapse
                title={t('common.advancedSettings', { defaultValue: 'Advanced settings' })}
                expanded={advancedExpanded}
                onExpandedChange={setAdvancedExpanded}
                icon={<Settings2 size={14} />}
              >
                <Text type="secondary">
                  <FileTextOutlined style={{ marginRight: 4 }} />
                  {t('hermes.provider.configJson', { defaultValue: 'Provider config (JSON)' })}
                </Text>
                <Text type="secondary" style={{ fontSize: 12 }}>
                  {t('hermes.provider.advancedHint', {
                    defaultValue: 'Full provider config that is written to config.yaml (name is set from the provider name).',
                  })}
                </Text>
                <JsonEditor
                  value={isRecordEmpty(providerJson) ? undefined : providerJson}
                  height={240}
                  mode="text"
                  onChange={(value, isValid) => {
                    if (isValid) {
                      setProviderJson(asRecord(value));
                    }
                    setProviderJsonValid(isValid);
                  }}
                />
              </ProviderConfigCollapse>
            </Form.Item>
          )}
        />
      </Form>
    </Modal>
  );
};

export default HermesProviderFormModal;
