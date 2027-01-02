import React from 'react';
import {
  Form,
  Input,
  Modal,
  Select,
  Space,
  Switch,
  Tooltip,
  Typography,
} from '@/ui';
import { QuestionCircleOutlined } from '@ant-design/icons';
import { Settings2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import JsonEditor from '@/components/common/JsonEditor';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import type { PiRuntimeProviderView } from '@/types/pi';
import {
  normalizeGatewayApiFormat,
  type GatewayApiFormat,
} from '@/features/coding/shared/gateway/providerProtocol';
import {
  CUSTOM_PROVIDER_ENDPOINT_KEY,
  type GatewayProviderEndpointProfile,
} from '@/features/coding/shared/gateway/providerProfiles';
import ProviderChannelPresetRow from '@/features/coding/shared/providerConfig/ProviderChannelPresetRow';
import ProviderConfigCollapse from '@/features/coding/shared/providerConfig/ProviderConfigCollapse';
import ProviderFormSections from '@/features/coding/shared/providerConfig/ProviderFormSections';
import {
  buildUniquePresetProviderKey,
  collectChannelPresetModels,
  resolveChannelPresetSelection,
  type ChannelPresetModelSeed,
} from '@/features/coding/shared/providerConfig/providerChannelPresets';
import { PI_API_OPTIONS } from '../utils/piApiOptions';
import { asRecord, getStringField } from '../utils/providerModels';
import { createDefaultProviderConfig, isRecordEmpty } from '../utils/providerConfig';

const { Text } = Typography;

/** Pi `models.json` `api` value each gateway channel protocol maps to. */
const PI_API_BY_CHANNEL_FORMAT: Record<GatewayApiFormat, string> = {
  openai_chat: 'openai-completions',
  openai_responses: 'openai-responses',
  anthropic_messages: 'anthropic-messages',
  gemini_native: 'google-generative-ai',
};

const PI_API_VALUES = new Set(PI_API_OPTIONS.map((option) => option.value));

/** Only offer channels whose protocol Pi can speak through `models.json`. */
const filterPiChannelEndpoint = (endpoint: GatewayProviderEndpointProfile): boolean => {
  const format = normalizeGatewayApiFormat(endpoint.apiFormat);
  return Boolean(format && PI_API_VALUES.has(PI_API_BY_CHANNEL_FORMAT[format]));
};

/** The form's own fields; the four JSON blocks live outside `Form`. */
export interface PiProviderFormValues {
  providerKey: string;
  displayName?: string;
  api?: string;
  baseUrl?: string;
  providerApiKey?: string;
  authHeader?: boolean;
}

export interface PiProviderDraft {
  values: PiProviderFormValues;
  credential: Record<string, unknown>;
  headers: Record<string, unknown>;
  compat: Record<string, unknown>;
  modelOverrides: Record<string, unknown>;
  /** Model catalog prescribed by the selected built-in channel (new providers only). */
  presetModels?: ChannelPresetModelSeed[];
}

interface PiProviderFormModalProps {
  open: boolean;
  /** The provider being edited; absent while adding (or copying). */
  provider?: PiRuntimeProviderView;
  /** Pre-fills from the source provider, saves as a new key. */
  copy?: boolean;
  /** Existing provider keys, used to pick a non-colliding key for a channel preset. */
  existingProviderKeys?: string[];
  saving?: boolean;
  onCancel: () => void;
  onSubmit: (draft: PiProviderDraft) => void;
}

// Same label/wrapper split as every other provider form (kimi / openclaw /
// codex): labels sit in a left column rather than above the field.
const labelColFor = (language: string) => ({ span: language === 'zh-CN' ? 4 : 6 });
const wrapperCol = { span: 20 };

/**
 * The Pi provider editor, in the shared horizontal form shape (SOP §4.0.2-A).
 *
 * Pi splits one provider across two files: the channel (`models.json`, edited
 * through the form fields) and the credential (`auth.json`, edited as free-form
 * JSON). The credential block therefore stays a JSON editor instead of becoming
 * an API-key field — it also carries OAuth objects and `$ENV` templates that a
 * single input cannot express.
 *
 * The top row pairs the shared built-in channel preset selector with the
 * protocol selector. Picking a built-in channel fills the protocol, endpoint,
 * display name (when the user has not typed one), a non-colliding provider key
 * (add mode) and hands the channel's model seeds back with the draft.
 *
 * The four advanced JSON blocks overwrite wholesale when non-empty and delete
 * their key when emptied. That is how `models.json` keeps its unknown fields:
 * this modal never rewrites what it does not own.
 */
const PiProviderFormModal: React.FC<PiProviderFormModalProps> = ({
  open,
  provider,
  copy = false,
  existingProviderKeys = [],
  saving = false,
  onCancel,
  onSubmit,
}) => {
  const { t, i18n } = useTranslation();
  const [form] = Form.useForm<PiProviderFormValues>();
  const [credentialJson, setCredentialJson] = React.useState<Record<string, unknown>>({});
  const [headersJson, setHeadersJson] = React.useState<Record<string, unknown>>({});
  const [compatJson, setCompatJson] = React.useState<Record<string, unknown>>({});
  const [modelOverridesJson, setModelOverridesJson] = React.useState<Record<string, unknown>>({});
  const [credentialValid, setCredentialValid] = React.useState(true);
  const [headersValid, setHeadersValid] = React.useState(true);
  const [compatValid, setCompatValid] = React.useState(true);
  const [modelOverridesValid, setModelOverridesValid] = React.useState(true);
  const [advancedExpanded, setAdvancedExpanded] = React.useState(false);
  const [channelSelectionKey, setChannelSelectionKey] = React.useState(
    CUSTOM_PROVIDER_ENDPOINT_KEY,
  );
  const [presetModels, setPresetModels] = React.useState<ChannelPresetModelSeed[]>([]);
  // Last values the channel preset wrote, so a later preset switch may replace
  // them but a user-typed value is never overwritten.
  const autoDisplayNameRef = React.useRef<string | undefined>(undefined);
  const autoProviderKeyRef = React.useRef<string | undefined>(undefined);

  React.useEffect(() => {
    if (!open) {
      return;
    }
    const isCopy = copy && Boolean(provider);
    const isExistingProviderEdit = Boolean(provider) && !isCopy;
    const providerConfig = provider?.modelsProvider
      ? asRecord(provider.modelsProvider)
      : isExistingProviderEdit
        ? {}
        : createDefaultProviderConfig();

    setCredentialJson(provider?.credential ? asRecord(provider.credential) : {});
    setHeadersJson(asRecord(providerConfig.headers));
    setCompatJson(asRecord(providerConfig.compat));
    setModelOverridesJson(asRecord(providerConfig.modelOverrides));
    setCredentialValid(true);
    setHeadersValid(true);
    setCompatValid(true);
    setModelOverridesValid(true);
    setAdvancedExpanded(false);
    setChannelSelectionKey(CUSTOM_PROVIDER_ENDPOINT_KEY);
    setPresetModels([]);
    autoDisplayNameRef.current = undefined;
    autoProviderKeyRef.current = undefined;
    form.setFieldsValue({
      providerKey: isCopy && provider ? `${provider.providerKey}_copy` : provider?.providerKey,
      displayName: getStringField(providerConfig, 'name'),
      api: getStringField(providerConfig, 'api') || undefined,
      baseUrl: getStringField(providerConfig, 'baseUrl'),
      providerApiKey: getStringField(providerConfig, 'apiKey'),
      authHeader: typeof providerConfig.authHeader === 'boolean'
        ? providerConfig.authHeader
        : undefined,
    });
  }, [open, provider, copy, form]);

  const isCustomChannel = resolveChannelPresetSelection(channelSelectionKey).isCustom;

  const handleChannelPresetChange = (selectionKey: string) => {
    setChannelSelectionKey(selectionKey);
    const selection = resolveChannelPresetSelection(selectionKey);
    if (selection.isCustom || !selection.profile || !selection.endpoint) {
      setPresetModels([]);
      return;
    }
    const { profile, endpoint } = selection;
    const channelFormat = normalizeGatewayApiFormat(endpoint.apiFormat);
    const apiValue = channelFormat ? PI_API_BY_CHANNEL_FORMAT[channelFormat] : undefined;
    form.setFieldsValue({
      ...(apiValue ? { api: apiValue } : {}),
      baseUrl: endpoint.baseUrl,
    });

    const currentDisplayName = form.getFieldValue('displayName') as string | undefined;
    if (!currentDisplayName || currentDisplayName === autoDisplayNameRef.current) {
      form.setFieldValue('displayName', profile.label);
      autoDisplayNameRef.current = profile.label;
    }

    // Only a brand-new provider picks its key from the preset; an edit keeps
    // its key and a copy keeps `<key>_copy`.
    if (!provider) {
      const currentProviderKey = form.getFieldValue('providerKey') as string | undefined;
      if (!currentProviderKey || currentProviderKey === autoProviderKeyRef.current) {
        const nextProviderKey = buildUniquePresetProviderKey(
          endpoint.configProviderId || profile.id,
          endpoint.id,
          existingProviderKeys,
        );
        form.setFieldValue('providerKey', nextProviderKey);
        autoProviderKeyRef.current = nextProviderKey;
      }
    }

    setPresetModels(collectChannelPresetModels(endpoint, profile).models);
  };

  const handleSubmit = async () => {
    if (!credentialValid || !headersValid || !compatValid || !modelOverridesValid) {
      return;
    }
    let values: PiProviderFormValues;
    try {
      values = await form.validateFields();
    } catch {
      // antd renders the field errors itself.
      return;
    }
    onSubmit({
      values,
      credential: { ...credentialJson },
      headers: { ...headersJson },
      compat: { ...compatJson },
      modelOverrides: { ...modelOverridesJson },
      ...(presetModels.length > 0 ? { presetModels: [...presetModels] } : {}),
    });
  };

  return (
    <Modal
      // A copy saves as a new key, so it is an "add" form, not an edit of the
      // source (`isEdit` has the same shape everywhere, see OpenClaw).
      title={provider && !copy
        ? t('pi.provider.editSupplierTitle', { name: provider.displayName })
        : t('pi.provider.addSupplierTitle')}
      open={open}
      width={STANDARD_FORM_MODAL_WIDTH}
      okText={t('common.save')}
      cancelText={t('common.cancel')}
      confirmLoading={saving}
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
          value={channelSelectionKey}
          onChange={handleChannelPresetChange}
          protocolControl={(
            <Form.Item name="api" noStyle>
              <Select
                allowClear
                showSearch
                options={PI_API_OPTIONS}
                disabled={!isCustomChannel}
                placeholder={t('pi.provider.apiTypePlaceholder')}
              />
            </Form.Item>
          )}
          filterEndpoint={filterPiChannelEndpoint}
        />
        <Form.Item
          label={t('pi.provider.providerKey')}
          name="providerKey"
          rules={[{ required: true, message: t('pi.provider.providerKeyRequired') }]}
        >
          <Input
            disabled={Boolean(provider) && !copy}
            placeholder={t('pi.provider.providerKeyPlaceholder')}
            onChange={() => {
              autoProviderKeyRef.current = undefined;
            }}
          />
        </Form.Item>
        <Form.Item label={t('pi.provider.displayName')} name="displayName">
          <Input
            placeholder={t('pi.provider.displayNamePlaceholder')}
            onChange={() => {
              autoDisplayNameRef.current = undefined;
            }}
          />
        </Form.Item>
        <Form.Item label={t('pi.provider.baseUrl')} name="baseUrl">
          <Input placeholder="https://api.example.com/v1" />
        </Form.Item>
        <Form.Item label={t('pi.provider.providerApiKey')} name="providerApiKey">
          <Input.Password autoComplete="off" />
        </Form.Item>
        <Form.Item
          label={(
            <Space size={4}>
              <span>{t('pi.provider.authHeader')}</span>
              <Tooltip title={t('pi.provider.authHeaderHint')}>
                <QuestionCircleOutlined style={{ color: 'var(--color-text-tertiary)' }} />
              </Tooltip>
            </Space>
          )}
          name="authHeader"
          valuePropName="checked"
        >
          <Switch />
        </Form.Item>

        <ProviderFormSections
          editable
          showBilling={false}
          showCustomHeaders={false}
          showModelRewrites={false}
          showModelServiceTiers={false}
          showNotes={false}
          notesResetKey="pi-provider-form-notes"
          advancedSettings={(
            <Form.Item wrapperCol={{ span: 24 }}>
              <ProviderConfigCollapse
                title={t('common.advancedSettings')}
                expanded={advancedExpanded}
                onExpandedChange={setAdvancedExpanded}
                icon={<Settings2 size={14} />}
              >
                <div>
                  <Text type="secondary" style={{ display: 'block', marginBottom: 6 }}>
                    {t('pi.provider.credentialAdvancedJson')}
                  </Text>
                  <JsonEditor
                    value={isRecordEmpty(credentialJson) ? undefined : credentialJson}
                    height={180}
                    onChange={(value, isValid) => {
                      if (isValid) {
                        setCredentialJson(asRecord(value));
                      }
                      setCredentialValid(isValid);
                    }}
                  />
                </div>
                <div>
                  <Text type="secondary" style={{ display: 'block', marginBottom: 6 }}>
                    {t('pi.provider.headersJson')}
                  </Text>
                  <JsonEditor
                    value={isRecordEmpty(headersJson) ? undefined : headersJson}
                    height={160}
                    onChange={(value, isValid) => {
                      if (isValid) {
                        setHeadersJson(asRecord(value));
                      }
                      setHeadersValid(isValid);
                    }}
                  />
                </div>
                <div>
                  <Text type="secondary" style={{ display: 'block', marginBottom: 6 }}>
                    {t('pi.provider.compatJson')}
                  </Text>
                  <JsonEditor
                    value={isRecordEmpty(compatJson) ? undefined : compatJson}
                    height={180}
                    onChange={(value, isValid) => {
                      if (isValid) {
                        setCompatJson(asRecord(value));
                      }
                      setCompatValid(isValid);
                    }}
                  />
                </div>
                <div>
                  <Text type="secondary" style={{ display: 'block', marginBottom: 6 }}>
                    {t('pi.provider.modelOverridesJson')}
                  </Text>
                  <JsonEditor
                    value={isRecordEmpty(modelOverridesJson) ? undefined : modelOverridesJson}
                    height={200}
                    onChange={(value, isValid) => {
                      if (isValid) {
                        setModelOverridesJson(asRecord(value));
                      }
                      setModelOverridesValid(isValid);
                    }}
                  />
                </div>
              </ProviderConfigCollapse>
            </Form.Item>
          )}
        />
      </Form>
    </Modal>
  );
};

export default PiProviderFormModal;
