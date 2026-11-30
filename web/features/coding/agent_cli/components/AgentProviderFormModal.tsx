import React from 'react';
import { Form, Input, Modal, Select, Spin } from 'antd';
import { useTranslation } from 'react-i18next';
import { useAppStore } from '@/stores';
import type { AgentApiFormat, AgentProvider } from '@/services/pluginAgentsApi';
import ProviderFormSections from '@/features/coding/shared/providerConfig/ProviderFormSections';
import { API_FORMAT_VALUES, parseModelIds } from '../utils/agentProviderForm';

export interface AgentProviderFormValues {
  name: string;
  baseUrl: string;
  apiKey: string;
  apiFormat: AgentApiFormat;
  defaultModel?: string;
  modelIds: string;
  notes?: string;
}

export interface AgentProviderFormModalProps {
  open: boolean;
  provider?: AgentProvider | null;
  /** Copy opens the "add" flow with the source provider's values pre-filled. */
  isCopy?: boolean;
  /** `models.management === 'full'`: the card's model section owns the list. */
  modelManagement: boolean;
  onCancel: () => void;
  onSubmit: (values: AgentProviderFormValues) => Promise<void>;
}

/**
 * The plugin agent provider dialog.
 *
 * It follows the same shape as every other coding provider form (§4.2.6 of the
 * onboarding SOP): the top fields stay here, while `ProviderFormSections` owns
 * the sections below them — the model list in the `modelMapping` slot and the
 * notes editor, which is a real field of `AgentProvider`. Billing / headers /
 * rewrites / service tiers are gateway-owned and an agent provider stores none
 * of them, so they are switched off rather than rendered as false fields.
 *
 * The dialog only edits fields. Sync / fetch / connectivity live on the card
 * and its model section, so the user can run them without this form open.
 */
const AgentProviderFormModal: React.FC<AgentProviderFormModalProps> = ({
  open,
  provider = null,
  isCopy = false,
  modelManagement,
  onCancel,
  onSubmit,
}) => {
  const { t } = useTranslation();
  const language = useAppStore((state) => state.language);
  const [form] = Form.useForm<AgentProviderFormValues>();
  const [submitting, setSubmitting] = React.useState(false);

  const labelCol = { span: language === 'zh-CN' ? 4 : 6 };
  const wrapperCol = { span: 20 };
  // A new key per open session: the notes fold starts collapsed again, and a
  // copied provider's note is not carried over from the source's session.
  const notesResetKey = `${open ? 'open' : 'closed'}:${provider?.id ?? 'new'}:${isCopy ? 'copy' : 'normal'}`;

  const watchedModelIds = Form.useWatch('modelIds', form) ?? '';
  const modelOptions = React.useMemo(
    () => parseModelIds(watchedModelIds).map((id) => ({ value: id, label: id })),
    [watchedModelIds],
  );
  const apiFormatOptions = React.useMemo(
    () => API_FORMAT_VALUES.map((value) => ({
      value,
      label: t(`agentCli.apiFormatOptions.${value}`),
    })),
    [t],
  );

  React.useEffect(() => {
    if (!open) {
      return;
    }
    form.resetFields();
    form.setFieldsValue({
      name: provider?.name ?? '',
      baseUrl: provider?.baseUrl ?? '',
      apiKey: provider?.apiKey ?? '',
      apiFormat: provider?.apiFormat ?? 'openai_chat',
      defaultModel: provider?.defaultModel || undefined,
      modelIds: provider?.models.map((model) => model.id).join('\n') ?? '',
      notes: provider?.notes ?? '',
    });
  }, [form, isCopy, open, provider]);

  /**
   * The page owns the save: it reports failures itself and closes the dialog on
   * success. A validation failure is the only thing handled here — antd already
   * renders the per-field messages.
   */
  const handleOk = async () => {
    let values: AgentProviderFormValues;
    try {
      values = await form.validateFields();
    } catch {
      return;
    }
    setSubmitting(true);
    try {
      await onSubmit(values);
    } finally {
      setSubmitting(false);
    }
  };

  const title = isCopy
    ? t('agentCli.copyProvider')
    : provider
      ? t('agentCli.editProvider')
      : t('agentCli.addProvider');

  // `full` model management keeps the list on the card section; the dialog must
  // not render a second editor that would write a stale copy back.
  const modelMapping = modelManagement ? undefined : (
    <>
      <Form.Item
        name="modelIds"
        label={t('agentCli.models')}
        extra={t('agentCli.modelsHint')}
      >
        <Input.TextArea rows={6} placeholder={t('agentCli.modelsPlaceholder')} />
      </Form.Item>
      <Form.Item name="defaultModel" label={t('agentCli.defaultModel')}>
        <Select
          allowClear
          placeholder={t('agentCli.defaultModelPlaceholder')}
          options={modelOptions}
        />
      </Form.Item>
    </>
  );

  return (
    <Modal
      open={open}
      title={title}
      okText={t('common.save')}
      cancelText={t('common.cancel')}
      width="min(920px, 92vw)"
      onOk={() => void handleOk()}
      onCancel={onCancel}
      okButtonProps={{ disabled: submitting }}
      destroyOnHidden
      forceRender
    >
      <Spin spinning={submitting}>
        <Form
          form={form}
          layout="horizontal"
          labelCol={labelCol}
          wrapperCol={wrapperCol}
        >
          <Form.Item
            name="name"
            label={t('agentCli.providerName')}
            rules={[{ required: true, message: t('agentCli.providerNameRequired') }]}
          >
            <Input placeholder={t('agentCli.namePlaceholder')} />
          </Form.Item>
          <Form.Item
            name="baseUrl"
            label={t('agentCli.baseUrl')}
            rules={[{ required: true, message: t('agentCli.baseUrlRequired') }]}
          >
            <Input placeholder={t('agentCli.baseUrlPlaceholder')} />
          </Form.Item>
          <Form.Item name="apiKey" label={t('agentCli.apiKey')}>
            <Input.Password autoComplete="off" />
          </Form.Item>
          <Form.Item
            name="apiFormat"
            label={t('agentCli.apiFormat')}
            rules={[{ required: true }]}
          >
            <Select options={apiFormatOptions} />
          </Form.Item>

          <ProviderFormSections
            editable
            showBilling={false}
            showCustomHeaders={false}
            showModelRewrites={false}
            showModelServiceTiers={false}
            showNotes
            notesRows={2}
            notesResetKey={notesResetKey}
            modelMapping={modelMapping}
          />
        </Form>
      </Spin>
    </Modal>
  );
};

export default AgentProviderFormModal;
