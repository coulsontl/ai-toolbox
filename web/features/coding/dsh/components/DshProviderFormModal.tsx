import React from 'react';
import {
  Form,
  Input,
  Modal,
  Select,
  Typography,
} from '@/ui';
import InlineNotice from '@/components/common/InlineNotice';
import { Settings2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import ImeSafeAutoComplete from '@/components/common/ImeSafeAutoComplete';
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
import type { DshBuiltinProvider, DshRuntimeProviderView } from '@/types/dsh';
import { DSH_API_OPTIONS } from '../utils/apiOptions';
import { asRecord, getStringField } from '../utils/providerModels';
import {
  createDefaultProviderConfig,
  isCatalogOwnedSaveTarget,
  isRecordEmpty,
} from '../utils/providerConfig';

const { Text } = Typography;

/** Search aliases for catalog routes whose common vendor product name differs. */
const BUILTIN_PROVIDER_SEARCH_ALIASES: Record<string, string> = {
  google: 'Gemini',
  'google-vertex': 'Gemini Vertex',
};

/** Map a shared gateway preset protocol onto dsh's `api` enum. */
const DSH_API_BY_GATEWAY_FORMAT: Record<string, string> = {
  openai_chat: 'openai-completions',
  openai_responses: 'openai-responses',
  anthropic_messages: 'anthropic-messages',
};

const dshApiForGatewayFormat = (apiFormat?: string | null): string | undefined => {
  const normalized = normalizeGatewayApiFormat(apiFormat);
  return normalized ? DSH_API_BY_GATEWAY_FORMAT[normalized] : undefined;
};

/** Built-in channel endpoints are offered only when dsh can speak their protocol. */
const isDshSupportedPresetEndpoint = (endpoint: GatewayProviderEndpointProfile): boolean =>
  Boolean(dshApiForGatewayFormat(endpoint.apiFormat));

/** The form's own fields; the JSON blocks live outside `Form`. */
export interface DshProviderFormValues {
  providerKey: string;
  displayName?: string;
  api?: string;
  baseUrl?: string;
  providerApiKey?: string;
}

export interface DshProviderDraft {
  values: DshProviderFormValues;
  modelOverrides: Record<string, unknown>;
  /** Model seeds staged from a built-in channel preset for a new provider. */
  presetModels?: ChannelPresetModelSeed[];
}

interface DshProviderFormModalProps {
  open: boolean;
  /** The provider being edited; absent while adding (or copying). */
  provider?: DshRuntimeProviderView;
  /** Pre-fills from the source provider, saves as a new key. */
  copy?: boolean;
  /** Adapter catalog routes offered by the add form. */
  builtinProviders?: DshBuiltinProvider[];
  /** Routes that already have user-layer config or a credential, hidden from add suggestions. */
  configuredProviderKeys?: string[];
  saving?: boolean;
  onCancel: () => void;
  onSubmit: (draft: DshProviderDraft) => void;
}

// Same label/wrapper split as every other provider form (kimi / openclaw /
// codex): labels sit in a left column rather than above the field.
const labelColFor = (language: string) => ({ span: language === 'zh-CN' ? 4 : 6 });
const wrapperCol = { span: 20 };

/**
 * The dsh provider editor, in the shared horizontal form shape.
 *
 * A built-in / catalog-backed route keeps its display name and wire protocol
 * from `llm-pi-ai`'s bundled catalog (official behavior), so editing one hides
 * those two fields instead of letting the page write values the engine ignores.
 * A custom route can pick a built-in channel preset (shared with Codex / Agent /
 * ZCode) that fills protocol, Base URL, name and — on add — a non-colliding key
 * plus the channel's recommended models.
 *
 * The API key is not part of the provider entry: dsh stores it in
 * `.credentials.yaml` under a `REF` name, and the page derives that ref. The
 * input here is therefore "set the secret", not "edit a config field".
 */
const DshProviderFormModal: React.FC<DshProviderFormModalProps> = ({
  open,
  provider,
  copy = false,
  builtinProviders,
  configuredProviderKeys,
  saving = false,
  onCancel,
  onSubmit,
}) => {
  const { t, i18n } = useTranslation();
  const [form] = Form.useForm<DshProviderFormValues>();
  const [modelOverridesJson, setModelOverridesJson] = React.useState<Record<string, unknown>>({});
  const [modelOverridesValid, setModelOverridesValid] = React.useState(true);
  const [advancedExpanded, setAdvancedExpanded] = React.useState(false);
  const [channelKey, setChannelKey] = React.useState<string>(CUSTOM_PROVIDER_ENDPOINT_KEY);
  const [presetModels, setPresetModels] = React.useState<ChannelPresetModelSeed[]>([]);
  /** Last display name this session auto-filled from a channel preset. */
  const autoFilledNameRef = React.useRef('');
  /** Last provider key this session auto-filled from a channel preset. */
  const autoFilledKeyRef = React.useRef('');
  /** Last Base URL this session auto-filled from a channel preset. */
  const autoFilledBaseUrlRef = React.useRef('');
  const providerKey = Form.useWatch('providerKey', form);

  const builtinProviderMap = React.useMemo(
    () => new Map((builtinProviders ?? []).map((item) => [item.key, item])),
    [builtinProviders],
  );
  // A new route whose key matches the catalog is catalog-owned even before it
  // has a provider view; without this, the add form would write the default
  // `openai-completions` over the provider's native protocol.
  const activeBuiltin = provider
    ? (copy ? undefined : builtinProviderMap.get(provider.providerKey))
    : providerKey
      ? builtinProviderMap.get(providerKey.trim())
      : undefined;
  // Catalog-backed routes get their name/protocol from the adapter catalog, so
  // editing them must not offer fields that would be dropped on save. The page
  // asks the same helper before writing, so the two cannot drift.
  const isBuiltInChannel = isCatalogOwnedSaveTarget(
    provider,
    copy,
    providerKey?.trim() ?? '',
    builtinProviders,
  );
  const isCustomChannel = channelKey === CUSTOM_PROVIDER_ENDPOINT_KEY;
  // A preset-generated key must avoid both the adapter catalog (otherwise a
  // DeepSeek preset would land on the catalog-owned `deepseek` route and lose
  // its `api` / `displayName` on save) and every existing user route.
  const blockedPresetProviderKeys = React.useMemo(
    () => [
      ...(builtinProviders ?? []).map((item) => item.key),
      ...(configuredProviderKeys ?? []),
    ],
    [builtinProviders, configuredProviderKeys],
  );
  const builtinOptions = React.useMemo(
    () => (builtinProviders ?? [])
      .filter((item) => !configuredProviderKeys?.includes(item.key))
      .map((item) => ({
        value: item.key,
        label: `${item.name} (${item.key})`,
      })),
    [builtinProviders, configuredProviderKeys],
  );
  const authNotice = activeBuiltin?.auth === 'oauth-only'
    ? t('dsh.provider.authOauthOnly', {
      defaultValue: '该厂商只提供账号登录，本页保存的 API Key 不会被使用；请先在 dsh 中完成登录。',
    })
    : activeBuiltin?.auth === 'extra-env'
      ? t('dsh.provider.authExtraEnv', {
        defaultValue: '该厂商除 API Key 外还需要项目/区域/账号等环境配置；仅填写 Key 可能无法调用。',
      })
      : '';

  React.useEffect(() => {
    if (!open) {
      return;
    }
    const isCopy = copy && Boolean(provider);
    const isExistingProviderEdit = Boolean(provider) && !isCopy;
    const providerConfig = provider?.provider
      ? asRecord(provider.provider)
      : isExistingProviderEdit
        ? {}
        : createDefaultProviderConfig();
    // A copy becomes a custom route, so it can only name one of the protocols
    // this build accepts as an explicit `api`. Native catalog protocols
    // (Google Generative AI, Bedrock, ...) cannot be written explicitly; the
    // user must pick a compatible protocol and endpoint for the copy.
    const copyableApi = isCopy
      && provider?.catalogApi
      && DSH_API_OPTIONS.some((option) => option.value === provider.catalogApi)
      ? provider.catalogApi
      : undefined;

    setModelOverridesJson(asRecord(providerConfig.modelOverrides));
    setModelOverridesValid(true);
    setAdvancedExpanded(false);
    setChannelKey(CUSTOM_PROVIDER_ENDPOINT_KEY);
    setPresetModels([]);
    autoFilledNameRef.current = '';
    autoFilledKeyRef.current = '';
    autoFilledBaseUrlRef.current = '';
    form.setFieldsValue({
      providerKey: isCopy && provider ? `${provider.providerKey}_copy` : provider?.providerKey,
      // A copied catalog route becomes a custom route (its key is new), so the
      // copy must own the name and protocol the source got from the catalog.
      displayName: getStringField(providerConfig, 'displayName')
        || (isCopy ? provider?.displayName : ''),
      api: getStringField(providerConfig, 'api') || copyableApi || undefined,
      baseUrl: getStringField(providerConfig, 'baseURL')
        || (copyableApi && provider?.catalogBaseUrl ? provider.catalogBaseUrl : ''),
      providerApiKey: provider?.apiKey || '',
    });
  }, [open, provider, copy, form]);

  // Typing a catalog provider key by hand switches the add form into the
  // catalog-owned branch; drop any preset staged for a built-in channel so it
  // cannot leak into that route.
  React.useEffect(() => {
    if (provider) {
      return;
    }
    const trimmedKey = providerKey?.trim() ?? '';
    if (!trimmedKey || !builtinProviderMap.has(trimmedKey)) {
      return;
    }
    setPresetModels([]);
    setChannelKey(CUSTOM_PROVIDER_ENDPOINT_KEY);
    // Clear a preset-populated Base URL so it does not leak onto a catalog route
    // (whose default comes from the adapter catalog), while keeping any URL the
    // user typed manually.
    const currentBaseUrl = String(form.getFieldValue('baseUrl') ?? '').trim();
    if (autoFilledBaseUrlRef.current && currentBaseUrl === autoFilledBaseUrlRef.current) {
      form.setFieldsValue({ baseUrl: '' });
    }
    autoFilledBaseUrlRef.current = '';
  }, [providerKey, provider, builtinProviderMap, form]);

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
      api: dshApiForGatewayFormat(endpoint.apiFormat),
      baseUrl: endpoint.baseUrl,
    });
    autoFilledBaseUrlRef.current = endpoint.baseUrl.trim();
    // Fill the display name only while it is empty or still holds the previous
    // auto-filled preset label; a user-typed name is never overwritten.
    const currentDisplayName = String(form.getFieldValue('displayName') ?? '').trim();
    if (!currentDisplayName || currentDisplayName === autoFilledNameRef.current) {
      form.setFieldsValue({ displayName: profile.label });
      autoFilledNameRef.current = profile.label;
    }
    if (provider) {
      return;
    }
    const currentKey = String(form.getFieldValue('providerKey') ?? '').trim();
    if (!currentKey || currentKey === autoFilledKeyRef.current) {
      const nextKey = buildUniquePresetProviderKey(
        endpoint.configProviderId || profile.id,
        endpoint.id,
        blockedPresetProviderKeys,
      );
      form.setFieldsValue({ providerKey: nextKey });
      autoFilledKeyRef.current = nextKey;
    }
    setPresetModels(collectChannelPresetModels(endpoint, profile).models);
  };

  const handleSubmit = async () => {
    if (!modelOverridesValid) {
      return;
    }
    let values: DshProviderFormValues;
    try {
      values = await form.validateFields();
    } catch {
      // antd renders the field errors itself.
      return;
    }
    onSubmit({
      values,
      modelOverrides: { ...modelOverridesJson },
      presetModels: !provider && presetModels.length > 0 ? presetModels : undefined,
    });
  };

  return (
    <Modal
      // A copy saves as a new key, so it is an "add" form, not an edit of the
      // source (`isEdit` has the same shape everywhere, see OpenClaw).
      title={provider && !copy
        ? t('dsh.provider.editSupplierTitle', { defaultValue: '编辑供应商', name: provider.displayName })
        : t('dsh.provider.addSupplierTitle', { defaultValue: '新增供应商' })}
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
        {!isBuiltInChannel && (
          <ProviderChannelPresetRow
            value={channelKey}
            onChange={handleChannelPresetChange}
            filterEndpoint={isDshSupportedPresetEndpoint}
            protocolControl={(
              <Form.Item name="api" noStyle>
                <Select
                  allowClear
                  showSearch
                  options={DSH_API_OPTIONS}
                  disabled={!isCustomChannel}
                  placeholder={t('dsh.provider.apiTypePlaceholder', { defaultValue: '选择 API 类型' })}
                />
              </Form.Item>
            )}
          />
        )}
        <Form.Item
          label={t('dsh.provider.providerKey', { defaultValue: '供应商 Key' })}
          name="providerKey"
          rules={[{
            required: true,
            message: t('dsh.provider.providerKeyRequired', { defaultValue: '请输入供应商 Key' }),
          }]}
          extra={!provider ? (
            <Text type="secondary" style={{ fontSize: 12 }}>
              {t('dsh.provider.providerKeyHint', {
                defaultValue: '可从内置厂商中选择，也可直接输入自定义 Key。',
              })}
            </Text>
          ) : undefined}
        >
          <ImeSafeAutoComplete
            disabled={Boolean(provider) && !copy}
            options={provider ? [] : builtinOptions}
            filterOption={(inputValue, option) => {
              const keyword = inputValue.trim().toLowerCase();
              const alias = BUILTIN_PROVIDER_SEARCH_ALIASES[option?.value ?? ''] ?? '';
              return `${option?.label ?? ''} ${option?.value ?? ''} ${alias}`
                .toLowerCase()
                .includes(keyword);
            }}
            placeholder={t('dsh.provider.providerKeyPlaceholder', {
              defaultValue: '选择内置厂商或输入自定义 Key',
            })}
          />
        </Form.Item>
        {authNotice && (
          <Form.Item label=" " colon={false}>
            <InlineNotice type="warning" title={authNotice} />
          </Form.Item>
        )}
        {!isBuiltInChannel && (
          <Form.Item
            label={t('dsh.provider.displayName', { defaultValue: '显示名称' })}
            name="displayName"
          >
            <Input
              placeholder={t('dsh.provider.displayNamePlaceholder', { defaultValue: '供应商显示名称' })}
            />
          </Form.Item>
        )}
        <Form.Item
          label={t('dsh.provider.baseUrl', { defaultValue: 'Base URL' })}
          name="baseUrl"
          extra={activeBuiltin?.baseUrl ? (
            <Text type="secondary" style={{ fontSize: 12 }}>
              {t('dsh.provider.baseUrlDefaultsTo', {
                defaultValue: '留空使用厂商默认地址：{{baseUrl}}',
                baseUrl: activeBuiltin.baseUrl,
              })}
            </Text>
          ) : undefined}
        >
          <Input placeholder={activeBuiltin ? activeBuiltin.baseUrl : 'https://api.deepseek.com/v1'} />
        </Form.Item>
        <Form.Item
          label={t('dsh.provider.providerApiKey', { defaultValue: 'API Key' })}
          name="providerApiKey"
        >
          <Input.Password
            autoComplete="off"
            placeholder={t('dsh.provider.providerApiKeyPlaceholder', {
              defaultValue: '输入 API Key 保存到凭证文件',
            })}
          />
        </Form.Item>

        <ProviderFormSections
          editable
          showBilling={false}
          showCustomHeaders={false}
          showModelRewrites={false}
          showModelServiceTiers={false}
          showNotes={false}
          notesResetKey="dsh-provider-form-notes"
          advancedSettings={(
            <Form.Item wrapperCol={{ span: 24 }}>
              <ProviderConfigCollapse
                title={t('common.advancedSettings')}
                expanded={advancedExpanded}
                onExpandedChange={setAdvancedExpanded}
                icon={<Settings2 size={14} />}
              >
                <Text type="secondary">
                  {t('dsh.provider.modelOverridesJson', {
                    defaultValue: '模型覆盖（modelOverrides）',
                  })}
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
              </ProviderConfigCollapse>
            </Form.Item>
          )}
        />
      </Form>
    </Modal>
  );
};

export default DshProviderFormModal;
