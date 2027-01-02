import React from 'react';
import { App, Form, Input, Modal, Select } from '@/ui';
import { Settings2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import JsonEditor from '@/components/common/JsonEditor';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import { findPresetModelById } from '@/constants/presetModels';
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
import {
  buildUniquePresetProviderKey,
  collectChannelPresetModels,
  resolveChannelPresetSelection,
  type ChannelPresetModelSeed,
} from '@/features/coding/shared/providerConfig/providerChannelPresets';
import { saveOmoNativeProvider } from '@/services/omoNativeApi';
import type { OmoNativeProvider } from '@/types/omoNative';
import { normalizePiModelCost } from '@/utils/piModelCost';
import { PI_INPUT_TYPES } from '@/utils/piModelMetadata';
import {
  OMO_NATIVE_API_OPTIONS,
  asRecord,
  buildFetchedOmoNativeModel,
  getStringField,
  isRecordEmpty,
  omoNativeApiToNpm,
} from '../utils/omoNativeProviders';

/** OmO Native `api` value each gateway channel protocol maps to. */
const OMO_NATIVE_API_BY_CHANNEL_FORMAT: Record<GatewayApiFormat, string> = {
  openai_chat: 'openai-completions',
  openai_responses: 'openai-responses',
  anthropic_messages: 'anthropic-messages',
  gemini_native: 'google-generative-ai',
};

const OMO_NATIVE_API_VALUES = new Set(OMO_NATIVE_API_OPTIONS.map((option) => option.value));

/** Only offer channels whose protocol OmO Native can speak. */
const filterOmoNativeChannelEndpoint = (endpoint: GatewayProviderEndpointProfile): boolean => {
  const format = normalizeGatewayApiFormat(endpoint.apiFormat);
  return Boolean(format && OMO_NATIVE_API_VALUES.has(OMO_NATIVE_API_BY_CHANNEL_FORMAT[format]));
};

/**
 * Convert a built-in channel preset model seed into a `models.json` entry.
 *
 * Mirrors Fetch Models: the id stays verbatim, a matching preset fills
 * capabilities, `cost` and `thinkingLevelMap` (nulls filtered), and the channel
 * catalog fills in what the preset lacks. senpi reads `thinkingLevelMap` —
 * never OMP's `thinking` object — and `models[].cost` is fail-closed, so the
 * cost is normalized once more before it can reach `models.json`.
 */
const buildOmoNativeModelFromChannelSeed = (
  seed: ChannelPresetModelSeed,
  providerApi?: string,
): Record<string, unknown> | null => {
  const modelId = seed.id?.trim();
  if (!modelId) {
    return null;
  }
  const matchedPreset = findPresetModelById(modelId, omoNativeApiToNpm(providerApi ?? ''));
  const model: Record<string, unknown> = {
    ...buildFetchedOmoNativeModel(
      { id: modelId, name: seed.displayName?.trim() || modelId },
      matchedPreset,
    ),
  };
  if (
    typeof seed.contextWindow === 'number'
    && seed.contextWindow > 0
    && model.contextWindow === undefined
  ) {
    model.contextWindow = seed.contextWindow;
  }
  const seedInputTypes = (seed.modalities?.input ?? []).filter((entry) => PI_INPUT_TYPES.has(entry));
  if (seedInputTypes.length > 0 && model.input === undefined) {
    model.input = seedInputTypes;
  }
  if (model.cost !== undefined) {
    const normalizedCost = normalizePiModelCost(model.cost);
    if (normalizedCost !== undefined) {
      model.cost = normalizedCost;
    } else {
      delete model.cost;
    }
  }
  return model;
};

interface OmoNativeProviderFormModalProps {
  open: boolean;
  /** Provider being edited; omit for "add". */
  provider?: OmoNativeProvider;
  /** True when the form is seeded from `provider` but saves as a new one (copy). */
  isCopy?: boolean;
  /** Existing provider keys, used to pick a non-colliding key for a channel preset. */
  existingProviderKeys?: string[];
  onCancel: () => void;
  /** Fired after a successful save: the list and the tray menu both need it. */
  onSaved: () => Promise<void> | void;
}

/**
 * OmO Native 的供应商编辑弹窗。
 *
 * 形态与其余 CLI 的 `*ProviderFormModal.tsx` 一致：**水平布局**
 * （`labelCol` / `wrapperCol`，字段一行一个），高级设置走共享的
 * `ProviderConfigCollapse`。**不套 `ProviderFormSections`**——那个组件无条件渲染
 * 「备注」，而本模块的 provider 存在引擎的 `models.json` 里，没有备注字段可存，
 * 加了就是写出没人读的键（网关计费/请求头/模型改写三个分区同理，本 CLI 不在网关
 * 支持列表内，一律不渲染）。
 *
 * 顶部一行把共享的内置渠道预设与 `api` 协议选择器放在一起：选中内置渠道会填好
 * 协议、Base URL、显示名（用户未手动改过时），并在新增模式下填一个不冲突的
 * provider key 与渠道推荐的模型种子。
 */
const OmoNativeProviderFormModal: React.FC<OmoNativeProviderFormModalProps> = ({
  open,
  provider,
  isCopy = false,
  existingProviderKeys = [],
  onCancel,
  onSaved,
}) => {
  const { t, i18n } = useTranslation();
  const { message } = App.useApp();
  const [form] = Form.useForm();
  const [headersJson, setHeadersJson] = React.useState<Record<string, unknown>>({});
  const [headersJsonValid, setHeadersJsonValid] = React.useState(true);
  const [advancedExpanded, setAdvancedExpanded] = React.useState(false);
  const [saving, setSaving] = React.useState(false);
  const [channelSelectionKey, setChannelSelectionKey] = React.useState(
    CUSTOM_PROVIDER_ENDPOINT_KEY,
  );
  const [presetModels, setPresetModels] = React.useState<ChannelPresetModelSeed[]>([]);
  // Last values the channel preset wrote, so a later preset switch may replace
  // them but a user-typed value is never overwritten.
  const autoDisplayNameRef = React.useRef<string | undefined>(undefined);
  const autoProviderKeyRef = React.useRef<string | undefined>(undefined);

  // 起点配置：`models` 目录与引擎写的未知键都要原样带走——保存一条 provider
  // 不能顺手删掉它的模型。
  const baseConfig = React.useMemo(() => asRecord(provider?.config), [provider]);

  React.useEffect(() => {
    if (!open) return;
    setHeadersJson(asRecord(baseConfig.headers));
    setHeadersJsonValid(true);
    setAdvancedExpanded(false);
    setChannelSelectionKey(CUSTOM_PROVIDER_ENDPOINT_KEY);
    setPresetModels([]);
    autoDisplayNameRef.current = undefined;
    autoProviderKeyRef.current = undefined;
    form.setFieldsValue({
      providerKey: isCopy && provider ? `${provider.key}_copy` : provider?.key,
      displayName: getStringField(baseConfig, 'name'),
      api: getStringField(baseConfig, 'api') || undefined,
      baseUrl: getStringField(baseConfig, 'baseUrl'),
      // 回填**明文**密钥：本应用是配置管理器，用户看自己的密钥是天经地义的，
      // 与 Claude Code / Codex / Kimi 的弹窗一致。复制模式下把源密钥也带过去
      // （用户多半就是要换个 key 用的同一家）。
      apiKey: provider?.apiKey ?? '',
    });
  }, [open, provider, isCopy, baseConfig, form]);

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
    const apiValue = channelFormat ? OMO_NATIVE_API_BY_CHANNEL_FORMAT[channelFormat] : undefined;
    form.setFieldsValue({
      ...(apiValue ? { api: apiValue } : {}),
      baseUrl: endpoint.baseUrl,
    });

    // Fill the display name only while it is empty or still holds the previous
    // auto-filled preset label; a user-typed name is never overwritten.
    const currentDisplayName = String(form.getFieldValue('displayName') ?? '').trim();
    if (!currentDisplayName || currentDisplayName === autoDisplayNameRef.current) {
      form.setFieldsValue({ displayName: profile.label });
      autoDisplayNameRef.current = profile.label;
    }

    // Only a brand-new provider takes its key and model catalog from the
    // preset; an edit keeps its key/models and a copy keeps `<key>_copy` and
    // the source model list.
    if (provider) {
      return;
    }
    const currentProviderKey = String(form.getFieldValue('providerKey') ?? '').trim();
    if (!currentProviderKey || currentProviderKey === autoProviderKeyRef.current) {
      const nextProviderKey = buildUniquePresetProviderKey(
        endpoint.configProviderId || profile.id,
        endpoint.id,
        existingProviderKeys,
      );
      form.setFieldsValue({ providerKey: nextProviderKey });
      autoProviderKeyRef.current = nextProviderKey;
    }
    setPresetModels(collectChannelPresetModels(endpoint, profile).models);
  };

  const handleSubmit = async () => {
    if (!headersJsonValid) return;
    const values = await form.validateFields();
    const providerKey = (values.providerKey as string | undefined)?.trim();
    if (!providerKey) {
      message.error(t('omoNative.providers.providerKeyRequired'));
      return;
    }

    setSaving(true);
    try {
      const nextConfig: Record<string, unknown> = { ...baseConfig };
      const setOptionalString = (key: string, value?: string) => {
        const trimmed = value?.trim();
        if (trimmed) {
          nextConfig[key] = trimmed;
        } else {
          delete nextConfig[key];
        }
      };
      setOptionalString('name', values.displayName);
      setOptionalString('api', values.api);
      setOptionalString('baseUrl', values.baseUrl);
      if (isRecordEmpty(headersJson)) {
        delete nextConfig.headers;
      } else {
        nextConfig.headers = headersJson;
      }

      // A newly added provider seeded from a built-in channel preset gets its
      // initial model list from that preset when it has no models yet. Edits
      // and copies keep whatever models the source provider already carries.
      if (!provider && presetModels.length > 0) {
        const currentModels = Array.isArray(nextConfig.models) ? nextConfig.models : [];
        if (currentModels.length === 0) {
          const providerApi = typeof nextConfig.api === 'string' ? nextConfig.api : undefined;
          const seededModels = presetModels
            .map((seed) => buildOmoNativeModelFromChannelSeed(seed, providerApi))
            .filter((model): model is Record<string, unknown> => model !== null);
          if (seededModels.length > 0) {
            nextConfig.models = seededModels;
          }
        }
      }

      await saveOmoNativeProvider({
        key: providerKey,
        config: nextConfig,
        apiKey: (values.apiKey as string | undefined)?.trim() || undefined,
      });
      message.success(t('common.success'));
      await onSaved();
    } catch (error) {
      console.error('Failed to save OmO Native provider:', error);
      message.error(t('common.error'));
    } finally {
      setSaving(false);
    }
  };

  const labelCol = { span: i18n.language === 'zh-CN' ? 4 : 6 };
  const wrapperCol = { span: 20 };

  return (
    <Modal
      // 不带 provider id：标题里的 id 是 `models.json` 的键，对用户不是身份，
      // 只是实现细节（与 ZCode / Kimi 的「编辑供应商」同）。要认人看表单里的
      // 「名称」字段。
      title={
        provider && !isCopy
          ? t('omoNative.providers.editSupplierTitle')
          : t('omoNative.providers.addSupplierTitle')
      }
      open={open}
      width={STANDARD_FORM_MODAL_WIDTH}
      confirmLoading={saving}
      okText={t('common.save')}
      cancelText={t('common.cancel')}
      onCancel={onCancel}
      onOk={() => void handleSubmit()}
      destroyOnHidden
    >
      <Form form={form} layout="horizontal" labelCol={labelCol} wrapperCol={wrapperCol}>
        <ProviderChannelPresetRow
          value={channelSelectionKey}
          onChange={handleChannelPresetChange}
          filterEndpoint={filterOmoNativeChannelEndpoint}
          protocolControl={(
            <Form.Item name="api" noStyle>
              {/* 留空是合法状态：上游允许 `api` 只写在模型级，此时 provider 级不写。 */}
              <Select
                options={OMO_NATIVE_API_OPTIONS}
                allowClear
                disabled={!isCustomChannel}
                placeholder={t('omoNative.providers.apiType')}
              />
            </Form.Item>
          )}
        />
        <Form.Item
          name="providerKey"
          label={t('omoNative.providers.providerKey')}
          rules={[{ required: true, message: t('omoNative.providers.providerKeyRequired') }]}
        >
          {/* 编辑时 key 是 `models.json` 的索引，改了等于换一条记录；
              复制走的虽也是这条记录，但要落成一个**新** key，所以可编辑。 */}
          <Input
            disabled={Boolean(provider) && !isCopy}
            placeholder="my-provider"
            onChange={() => {
              autoProviderKeyRef.current = undefined;
            }}
          />
        </Form.Item>
        <Form.Item name="displayName" label={t('omoNative.providers.displayName')}>
          <Input
            placeholder={t('omoNative.providers.displayNamePlaceholder')}
            onChange={() => {
              autoDisplayNameRef.current = undefined;
            }}
          />
        </Form.Item>
        <Form.Item name="baseUrl" label={t('omoNative.providers.baseUrl')}>
          <Input placeholder="https://api.example.com/v1" />
        </Form.Item>
        <Form.Item
          name="apiKey"
          label={t('omoNative.providers.providerApiKey')}
          extra={<span style={{ fontSize: 12 }}>{t('omoNative.providers.apiKeyHint')}</span>}
        >
          <Input.Password autoComplete="off" />
        </Form.Item>

        <Form.Item wrapperCol={{ span: 24 }}>
          <ProviderConfigCollapse
            title={t('omoNative.providers.headersJson')}
            expanded={advancedExpanded}
            onExpandedChange={setAdvancedExpanded}
            icon={<Settings2 size={14} />}
          >
            <JsonEditor
              value={isRecordEmpty(headersJson) ? undefined : headersJson}
              height={160}
              onChange={(value, isValid) => {
                if (isValid) setHeadersJson(asRecord(value));
                setHeadersJsonValid(isValid);
              }}
            />
          </ProviderConfigCollapse>
        </Form.Item>
      </Form>
    </Modal>
  );
};

export default OmoNativeProviderFormModal;
