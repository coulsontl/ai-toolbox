import React from 'react';
import {
  Button,
  Form,
  Input,
  Modal,
  Select,
  Typography,
} from 'antd';
import InlineNotice from '@/components/common/InlineNotice';
import { DownOutlined, RightOutlined } from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import ImeSafeAutoComplete from '@/components/common/ImeSafeAutoComplete';
import JsonEditor from '@/components/common/JsonEditor';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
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
    onSubmit({ values, modelOverrides: { ...modelOverridesJson } });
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
      onCancel={onCancel}
      onOk={() => void handleSubmit()}
      destroyOnHidden
    >
      <Form
        form={form}
        layout="horizontal"
        labelCol={labelColFor(i18n.language)}
        wrapperCol={wrapperCol}
        style={{ marginTop: 24 }}
      >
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
        {!isBuiltInChannel && (
          <Form.Item
            label={t('dsh.provider.apiType', { defaultValue: 'API 类型' })}
            name="api"
            extra={(
              <Text type="secondary" style={{ fontSize: 12 }}>
                {t('dsh.provider.configSection', { defaultValue: '连接配置' })}
              </Text>
            )}
          >
            <Select
              allowClear
              showSearch
              options={DSH_API_OPTIONS}
              placeholder={t('dsh.provider.apiTypePlaceholder', { defaultValue: '选择 API 类型' })}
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

        <div style={{ marginBottom: advancedExpanded ? 16 : 0 }}>
          <Button
            type="link"
            onClick={() => setAdvancedExpanded((value) => !value)}
            style={{ padding: 0, height: 'auto' }}
          >
            {advancedExpanded ? <DownOutlined /> : <RightOutlined />}
            <span style={{ marginLeft: 4 }}>{t('common.advancedSettings')}</span>
          </Button>
        </div>

        {advancedExpanded && (
          <div style={{ marginBottom: 16 }}>
            <Text type="secondary">{t('dsh.provider.modelOverridesJson', {
              defaultValue: '模型覆盖（modelOverrides）',
            })}</Text>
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
        )}
      </Form>
    </Modal>
  );
};

export default DshProviderFormModal;
