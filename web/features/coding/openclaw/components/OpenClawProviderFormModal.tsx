import React from 'react';
import { Modal, Form, Input, Select, Button, Switch } from '@/ui';
import { EyeOutlined, EyeInvisibleOutlined } from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import { useAppStore } from '@/stores';
import type { OpenClawProviderConfig } from '@/types/openclaw';
import { hasOpenClawUserAgent } from '../utils/providerHeaders';

const API_PROTOCOLS = [
  { value: 'openai-completions', label: 'OpenAI Completions' },
  { value: 'openai-responses', label: 'OpenAI Responses' },
  { value: 'anthropic-messages', label: 'Anthropic Messages' },
  { value: 'google-generative-ai', label: 'Google Generative AI' },
  { value: 'bedrock-converse-stream', label: 'Bedrock Converse Stream' },
];

export interface ProviderFormValues {
  providerId: string;
  baseUrl?: string;
  apiKey?: string;
  api?: string;
  /** 是否发送浏览器 User-Agent(写入 headers["User-Agent"]) */
  userAgent?: boolean;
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

  const labelCol = { span: language === 'zh-CN' ? 4 : 6 };
  const wrapperCol = { span: 20 };

  React.useEffect(() => {
    if (modalOpen) {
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

  const handleOk = async () => {
    try {
      const values = await form.validateFields();
      onSubmit(values);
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
        style={{ marginTop: 24 }}
        autoComplete="off"
      >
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
          />
        </Form.Item>

        <Form.Item name="api" label={t('openclaw.providers.apiProtocol')}>
          <Select
            options={API_PROTOCOLS}
            showSearch
            optionFilterProp="label"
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
