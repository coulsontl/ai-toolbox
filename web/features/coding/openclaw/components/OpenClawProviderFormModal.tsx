import React from 'react';
import { Modal, Form, Input, Select, Button, Switch } from '@/ui';
import { EyeOutlined, EyeInvisibleOutlined } from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import { useAppStore } from '@/stores';
import type { OpenClawProviderConfig } from '@/types/openclaw';
import {
  normalizeGatewayApiFormat,
  type GatewayApiFormat,
} from '@/features/coding/shared/gateway/providerProtocol';
import {
  CUSTOM_PROVIDER_ENDPOINT_KEY,
  type GatewayProviderEndpointProfile,
} from '@/features/coding/shared/gateway/providerProfiles';
import ProviderChannelPresetRow from '@/features/coding/shared/providerConfig/ProviderChannelPresetRow';
import {
  buildUniquePresetProviderKey,
  collectChannelPresetModels,
  resolveChannelPresetSelection,
  type ChannelPresetModelSeed,
} from '@/features/coding/shared/providerConfig/providerChannelPresets';
import { hasOpenClawUserAgent } from '../utils/providerHeaders';

const API_PROTOCOLS = [
  { value: 'openai-completions', label: 'OpenAI Completions' },
  { value: 'openai-responses', label: 'OpenAI Responses' },
  { value: 'anthropic-messages', label: 'Anthropic Messages' },
  { value: 'google-generative-ai', label: 'Google Generative AI' },
  { value: 'bedrock-converse-stream', label: 'Bedrock Converse Stream' },
];

/** OpenClaw `api` value each gateway channel protocol maps to. */
const OPENCLAW_API_BY_CHANNEL_FORMAT: Record<GatewayApiFormat, string> = {
  openai_chat: 'openai-completions',
  openai_responses: 'openai-responses',
  anthropic_messages: 'anthropic-messages',
  gemini_native: 'google-generative-ai',
};

const OPENCLAW_API_VALUES = new Set(API_PROTOCOLS.map((option) => option.value));

/** Only offer channels whose protocol OpenClaw can speak. */
const filterOpenClawChannelEndpoint = (endpoint: GatewayProviderEndpointProfile): boolean => {
  const format = normalizeGatewayApiFormat(endpoint.apiFormat);
  return Boolean(format && OPENCLAW_API_VALUES.has(OPENCLAW_API_BY_CHANNEL_FORMAT[format]));
};

export interface ProviderFormValues {
  providerId: string;
  baseUrl?: string;
  apiKey?: string;
  api?: string;
  /** 是否发送浏览器 User-Agent(写入 headers["User-Agent"]) */
  userAgent?: boolean;
  /** Model catalog prescribed by the selected built-in channel (new providers only). */
  presetModels?: ChannelPresetModelSeed[];
}

interface Props {
  open: boolean;
  editingProvider?: { id: string; config: OpenClawProviderConfig } | null;
  /**
   * 表单预填 `editingProvider` 但保存为**新**记录（复制）。provider id 加
   * `_copy` 后缀，且保持可编辑，让用户改成自己要的（与 ZCode / OmO 一致）。
   */
  isCopy?: boolean;
  existingIds: string[];
  onCancel: () => void;
  onSubmit: (values: ProviderFormValues) => void;
  /** Kept for restore; OpenCode import entry is currently hidden. */
  onOpenImport?: () => void;
}

const OpenClawProviderFormModal: React.FC<Props> = ({
  open: modalOpen,
  editingProvider,
  isCopy = false,
  existingIds,
  onCancel,
  onSubmit,
  onOpenImport: _onOpenImport,
}) => {
  const { t } = useTranslation();
  const language = useAppStore((state) => state.language);
  const [form] = Form.useForm();
  // 复制走的是「新增」路径（新 id），只是预填了来源 provider 的值。
  const isEdit = !!editingProvider && !isCopy;
  const [showApiKey, setShowApiKey] = React.useState(false);
  const [channelSelectionKey, setChannelSelectionKey] = React.useState(
    CUSTOM_PROVIDER_ENDPOINT_KEY,
  );
  const [presetModels, setPresetModels] = React.useState<ChannelPresetModelSeed[]>([]);
  // Last provider id the channel preset auto-filled, so a later preset switch may
  // replace it but a user-typed id is never overwritten.
  const autoProviderKeyRef = React.useRef<string | undefined>(undefined);

  const labelCol = { span: language === 'zh-CN' ? 4 : 6 };
  const wrapperCol = { span: 20 };

  React.useEffect(() => {
    if (modalOpen) {
      setChannelSelectionKey(CUSTOM_PROVIDER_ENDPOINT_KEY);
      setPresetModels([]);
      autoProviderKeyRef.current = undefined;
      if (editingProvider) {
        form.setFieldsValue({
          providerId: isCopy ? `${editingProvider.id}_copy` : editingProvider.id,
          baseUrl: editingProvider.config.baseUrl || '',
          apiKey: editingProvider.config.apiKey || '',
          api: editingProvider.config.api || 'openai-completions',
          userAgent: hasOpenClawUserAgent(editingProvider.config),
        });
      } else {
        form.resetFields();
        form.setFieldsValue({ api: 'openai-completions', userAgent: false });
      }
      setShowApiKey(false);
    }
  }, [modalOpen, editingProvider, isCopy, form]);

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
    const apiValue = channelFormat ? OPENCLAW_API_BY_CHANNEL_FORMAT[channelFormat] : undefined;
    form.setFieldsValue({
      ...(apiValue ? { api: apiValue } : {}),
      baseUrl: endpoint.baseUrl,
    });

    // Only a brand-new provider takes its id and model catalog from the
    // preset; an edit keeps its id/models and a copy keeps `<id>_copy` and the
    // source model list.
    if (!editingProvider) {
      const currentProviderId = String(form.getFieldValue('providerId') ?? '').trim();
      if (!currentProviderId || currentProviderId === autoProviderKeyRef.current) {
        const nextProviderId = buildUniquePresetProviderKey(
          endpoint.configProviderId || profile.id,
          endpoint.id,
          existingIds,
        );
        form.setFieldsValue({ providerId: nextProviderId });
        autoProviderKeyRef.current = nextProviderId;
      }
      setPresetModels(collectChannelPresetModels(endpoint, profile).models);
    }
  };

  const handleOk = async () => {
    try {
      const values = await form.validateFields();
      onSubmit({
        ...values,
        ...(!editingProvider && presetModels.length > 0 ? { presetModels: [...presetModels] } : {}),
      });
    } catch {
      // validation error
    }
  };

  return (
    <Modal
      title={isEdit ? t('openclaw.providers.editProvider') : t('openclaw.providers.addProvider')}
      open={modalOpen}
      onCancel={onCancel}
      footer={[
        <Button key="cancel" onClick={onCancel}>
          {t('common.cancel')}
        </Button>,
        <Button key="submit" type="primary" onClick={handleOk}>
          {t('common.save')}
        </Button>,
      ]}
      width={STANDARD_FORM_MODAL_WIDTH}
      destroyOnHidden
    >
      <Form
        form={form}
        layout="horizontal"
        labelCol={labelCol}
        wrapperCol={wrapperCol}
        autoComplete="off"
      >
        <ProviderChannelPresetRow
          value={channelSelectionKey}
          onChange={handleChannelPresetChange}
          filterEndpoint={filterOpenClawChannelEndpoint}
          protocolControl={(
            <Form.Item name="api" noStyle>
              <Select
                options={API_PROTOCOLS}
                showSearch
                optionFilterProp="label"
                disabled={!isCustomChannel}
              />
            </Form.Item>
          )}
        />

        <Form.Item
          name="providerId"
          label={t('openclaw.providers.providerId')}
          rules={[
            { required: true, message: t('common.required') },
            {
              validator: (_, value) => {
                if (!isEdit && value && existingIds.includes(value)) {
                  return Promise.reject(new Error('Provider ID already exists'));
                }
                return Promise.resolve();
              },
            },
          ]}
        >
          <Input
            placeholder={t('openclaw.providers.providerIdPlaceholder')}
            disabled={isEdit}
            onChange={() => {
              autoProviderKeyRef.current = undefined;
            }}
          />
        </Form.Item>

        <Form.Item name="baseUrl" label={t('openclaw.providers.baseUrl')}>
          <Input placeholder={t('openclaw.providers.baseUrlPlaceholder')} />
        </Form.Item>

        <Form.Item name="apiKey" label={t('openclaw.providers.apiKey')}>
          <Input
            type={showApiKey ? 'text' : 'password'}
            placeholder={t('openclaw.providers.apiKeyPlaceholder')}
            suffix={
              <Button
                type="text"
                size="small"
                icon={showApiKey ? <EyeInvisibleOutlined /> : <EyeOutlined />}
                onClick={() => setShowApiKey(!showApiKey)}
                style={{ marginRight: -8 }}
              />
            }
          />
        </Form.Item>

        <Form.Item
          name="userAgent"
          label={t('openclaw.providers.userAgent')}
          valuePropName="checked"
          extra={t('openclaw.providers.userAgentHint')}
        >
          <Switch />
        </Form.Item>
      </Form>
    </Modal>
  );
};

export default OpenClawProviderFormModal;
