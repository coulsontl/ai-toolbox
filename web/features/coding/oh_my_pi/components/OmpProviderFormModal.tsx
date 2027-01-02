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
import type { OmpRuntimeProviderView } from '@/types/ohMyPi';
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
import {
  OMP_API_DESCRIPTION_I18N_KEYS,
  OMP_API_OPTIONS,
} from '../utils/ompApiOptions';
import { asRecord, isRecordEmpty } from '../utils/ompProviderConfig';
import {
  resolveOmpAutomaticBaseUrlChange,
  resolveOmpProviderFormInitialState,
  type OmpProviderFormValues,
} from '../utils/ompProviderForm';

const { Text } = Typography;

/** OMP `api` value each gateway channel protocol maps to. */
const OMP_API_BY_CHANNEL_FORMAT: Record<GatewayApiFormat, string> = {
  openai_chat: 'openai-completions',
  openai_responses: 'openai-responses',
  anthropic_messages: 'anthropic-messages',
  gemini_native: 'google-generative-ai',
};

const OMP_API_VALUES = new Set<string>(OMP_API_OPTIONS.map((option) => option.value));

/** Only offer channels whose protocol OMP can speak through `models.yml`. */
const filterOmpChannelEndpoint = (endpoint: GatewayProviderEndpointProfile): boolean => {
  const format = normalizeGatewayApiFormat(endpoint.apiFormat);
  return Boolean(format && OMP_API_VALUES.has(OMP_API_BY_CHANNEL_FORMAT[format]));
};

/** The form's own fields; the three JSON blocks live outside `Form`. */
export type { OmpProviderFormValues };

export interface OmpProviderDraft {
  values: OmpProviderFormValues;
  headers: Record<string, unknown>;
  compat: Record<string, unknown>;
  modelOverrides: Record<string, unknown>;
  /** Model catalog prescribed by the selected built-in channel (new providers only). */
  presetModels?: ChannelPresetModelSeed[];
}

interface OmpProviderFormModalProps {
  open: boolean;
  /** The provider being edited; absent while adding (or copying). */
  provider?: OmpRuntimeProviderView;
  /** Pre-fills from the source provider, saves as a new key. */
  copy?: boolean;
  /** Existing provider keys, used to pick a non-colliding key for a channel preset. */
  existingProviderKeys?: string[];
  saving?: boolean;
  onCancel: () => void;
  onSubmit: (draft: OmpProviderDraft) => void;
}

// Same label/wrapper split as every other provider form (kimi / openclaw /
// codex): labels sit in a left column rather than above the field.
const labelColFor = (language: string) => ({ span: language === 'zh-CN' ? 4 : 6 });
const wrapperCol = { span: 20 };

/**
 * The Oh My Pi provider editor, in the shared horizontal form shape.
 *
 * OMP has no separate credential file: the API key is a key on the provider in
 * `models.yml`, so there is no credential JSON editor here (unlike Pi). The
 * three advanced JSON blocks are the ones the round-trip preserves verbatim.
 *
 * The top row pairs the shared built-in channel preset selector with the
 * protocol selector. Picking a built-in channel fills the protocol, endpoint,
 * display name (when the user has not typed one), a non-colliding provider key
 * (add mode) and hands the channel's model seeds back with the draft.
 *
 * Changing `api` fills in that protocol's default endpoint **only while the
 * user has not typed one**: the base URL may be auto-filled once, but once it
 * differs from the last automatic value it is the user's, and switching the
 * protocol must not overwrite it. A channel preset also owns the endpoint, so
 * it clears the automatic marker and later protocol switches leave it alone.
 */
const OmpProviderFormModal: React.FC<OmpProviderFormModalProps> = ({
  open,
  provider,
  copy = false,
  existingProviderKeys = [],
  saving = false,
  onCancel,
  onSubmit,
}) => {
  const { t, i18n } = useTranslation();
  const [form] = Form.useForm<OmpProviderFormValues>();
  const [headersJson, setHeadersJson] = React.useState<Record<string, unknown>>({});
  const [compatJson, setCompatJson] = React.useState<Record<string, unknown>>({});
  const [modelOverridesJson, setModelOverridesJson] = React.useState<Record<string, unknown>>({});
  const [headersValid, setHeadersValid] = React.useState(true);
  const [compatValid, setCompatValid] = React.useState(true);
  const [modelOverridesValid, setModelOverridesValid] = React.useState(true);
  const [advancedExpanded, setAdvancedExpanded] = React.useState(false);
  const [channelSelectionKey, setChannelSelectionKey] = React.useState(
    CUSTOM_PROVIDER_ENDPOINT_KEY,
  );
  const [presetModels, setPresetModels] = React.useState<ChannelPresetModelSeed[]>([]);
  const automaticBaseUrlRef = React.useRef<string | undefined>(undefined);
  // Last values the channel preset wrote, so a later preset switch may replace
  // them but a user-typed value is never overwritten.
  const autoDisplayNameRef = React.useRef<string | undefined>(undefined);
  const autoProviderKeyRef = React.useRef<string | undefined>(undefined);

  React.useEffect(() => {
    if (!open) {
      return;
    }
    const initialState = resolveOmpProviderFormInitialState(provider, copy);
    automaticBaseUrlRef.current = initialState.automaticBaseUrl;

    setHeadersJson(initialState.jsonBlocks.headers);
    setCompatJson(initialState.jsonBlocks.compat);
    setModelOverridesJson(initialState.jsonBlocks.modelOverrides);
    setHeadersValid(true);
    setCompatValid(true);
    setModelOverridesValid(true);
    setAdvancedExpanded(false);
    setChannelSelectionKey(CUSTOM_PROVIDER_ENDPOINT_KEY);
    setPresetModels([]);
    autoDisplayNameRef.current = undefined;
    autoProviderKeyRef.current = undefined;
    form.setFieldsValue(initialState.values);
  }, [open, provider, copy, form]);

  const isCustomChannel = resolveChannelPresetSelection(channelSelectionKey).isCustom;

  const handleApiChange = (apiValue?: string) => {
    const change = resolveOmpAutomaticBaseUrlChange(
      apiValue,
      form.getFieldValue('baseUrl'),
      automaticBaseUrlRef.current,
    );
    automaticBaseUrlRef.current = change.automaticBaseUrl;
    if (change.baseUrl !== undefined) {
      form.setFieldValue('baseUrl', change.baseUrl);
    }
  };

  const handleChannelPresetChange = (selectionKey: string) => {
    setChannelSelectionKey(selectionKey);
    const selection = resolveChannelPresetSelection(selectionKey);
    if (selection.isCustom || !selection.profile || !selection.endpoint) {
      setPresetModels([]);
      return;
    }
    const { profile, endpoint } = selection;
    const channelFormat = normalizeGatewayApiFormat(endpoint.apiFormat);
    const apiValue = channelFormat ? OMP_API_BY_CHANNEL_FORMAT[channelFormat] : undefined;
    // The preset owns the endpoint now: switching back to Custom or changing
    // the protocol later must not overwrite it through the automatic rule.
    automaticBaseUrlRef.current = undefined;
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
    if (!headersValid || !compatValid || !modelOverridesValid) {
      return;
    }
    let values: OmpProviderFormValues;
    try {
      values = await form.validateFields();
    } catch {
      // antd renders the field errors itself.
      return;
    }
    onSubmit({
      values,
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
        ? t('ohMyPi.provider.editSupplierTitle', { name: provider.displayName })
        : t('ohMyPi.provider.addSupplierTitle')}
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
                options={OMP_API_OPTIONS.map((option) => ({
                  ...option,
                  title: t(OMP_API_DESCRIPTION_I18N_KEYS[option.value]),
                }))}
                placeholder={t('ohMyPi.provider.apiTypePlaceholder')}
                onChange={handleApiChange}
                disabled={!isCustomChannel}
                optionRender={(option) => (
                  <div style={{ display: 'flex', flexDirection: 'column' }}>
                    <span>{option.label}</span>
                    {/* `whiteSpace: 'normal'` is load-bearing, not decoration: antd
                        gives every option row `text-ellipsis`, i.e. `nowrap` +
                        overflow hidden, so a 40+-character protocol description
                        would render as one cut-off line. The old inline page had
                        this rule on `.apiOptionDescription`; moving the form into
                        this modal dropped it (found 2026-10-22). */}
                    <span
                      style={{
                        fontSize: 10,
                        lineHeight: '14px',
                        color: 'var(--color-text-tertiary)',
                        whiteSpace: 'normal',
                      }}
                    >
                      {t(OMP_API_DESCRIPTION_I18N_KEYS[option.value as keyof typeof OMP_API_DESCRIPTION_I18N_KEYS])}
                    </span>
                  </div>
                )}
              />
            </Form.Item>
          )}
          filterEndpoint={filterOmpChannelEndpoint}
        />
        <Form.Item
          label={t('ohMyPi.provider.providerKey')}
          name="providerKey"
          rules={[{ required: true, message: t('ohMyPi.provider.providerKeyRequired') }]}
        >
          <Input
            disabled={Boolean(provider) && !copy}
            placeholder={t('ohMyPi.provider.providerKeyPlaceholder')}
            onChange={() => {
              autoProviderKeyRef.current = undefined;
            }}
          />
        </Form.Item>
        <Form.Item label={t('ohMyPi.provider.displayName')} name="displayName">
          <Input
            placeholder={t('ohMyPi.provider.displayNamePlaceholder')}
            onChange={() => {
              autoDisplayNameRef.current = undefined;
            }}
          />
        </Form.Item>
        <Form.Item label={t('ohMyPi.provider.baseUrl')} name="baseUrl">
          <Input
            placeholder="https://api.example.com/v1"
            onChange={() => {
              // Touching the endpoint makes it the user's: the next protocol
              // switch must not replace it.
              automaticBaseUrlRef.current = undefined;
            }}
          />
        </Form.Item>
        <Form.Item label={t('ohMyPi.provider.providerApiKey')} name="providerApiKey">
          <Input.Password autoComplete="off" />
        </Form.Item>
        <Form.Item
          label={(
            <Space size={4}>
              <span>{t('ohMyPi.provider.authHeader')}</span>
              <Tooltip title={t('ohMyPi.provider.authHeaderHint')}>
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
          notesResetKey="omp-provider-form-notes"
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
                    {t('ohMyPi.provider.headersJson')}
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
                    {t('ohMyPi.provider.compatJson')}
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
                    {t('ohMyPi.provider.modelOverridesJson')}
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

export default OmpProviderFormModal;
