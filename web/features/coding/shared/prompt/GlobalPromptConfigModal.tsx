import React from 'react';
import { Button, Form, Input, Modal, Select, Typography } from 'antd';
import { useTranslation } from 'react-i18next';
import { LOCAL_CONFIG_ID } from '../localConfig';
import InlineNotice from '@/components/common/InlineNotice';
import MarkdownEditor from '@/components/common/MarkdownEditor';
import {
  PROMPT_EDITOR_MODAL_HEIGHT,
  PROMPT_EDITOR_MODAL_MULTI_TARGET_HEIGHT,
  STANDARD_FORM_MODAL_WIDTH,
} from '@/components/common/modalLayout';
import type {
  GlobalPromptConfig,
  GlobalPromptTargetFileOption,
} from '@/types/globalPrompt';
import styles from './GlobalPromptSettings.module.less';

const { Text } = Typography;

export interface GlobalPromptConfigFormValues {
  name: string;
  content: string;
  targetFile?: string;
}

interface GlobalPromptConfigModalProps {
  open: boolean;
  /** Tool name interpolated into the name placeholder ("Default <tool> assistant"). */
  toolName: string;
  /** Prompt file the content is applied to (e.g. `AGENTS.md`), used in the
   *  content placeholder and the local-file hint. */
  promptFileName: string;
  initialValues?: Partial<GlobalPromptConfig>;
  /**
   * Optional list of selectable target files. Only rendered when provided so
   * single-file CLIs keep their existing modal layout untouched.
   */
  targetFileOptions?: GlobalPromptTargetFileOption[];
  defaultTargetFile?: string;
  /**
   * Shows the name but refuses to change it.
   *
   * The identity files are a fixed set whose name *is* the file on disk
   * (`IDENTITY.md`), so renaming one is not an operation that exists. The field
   * stays a real `Form.Item` — `validateFields` only collects registered fields,
   * and the submit path needs the name — it is simply disabled.
   */
  nameReadOnly?: boolean;
  onCancel: () => void;
  onSuccess: (values: GlobalPromptConfigFormValues) => Promise<void> | void;
}

const GlobalPromptConfigModal: React.FC<GlobalPromptConfigModalProps> = ({
  open,
  toolName,
  promptFileName,
  initialValues,
  targetFileOptions,
  defaultTargetFile,
  nameReadOnly = false,
  onCancel,
  onSuccess,
}) => {
  const { t } = useTranslation();
  const [form] = Form.useForm<GlobalPromptConfigFormValues>();
  const [saving, setSaving] = React.useState(false);
  const hasTargetFileOptions = Boolean(targetFileOptions && targetFileOptions.length > 0);
  const selectedTargetFile = Form.useWatch('targetFile', form);

  const effectiveTargetFile = hasTargetFileOptions
    ? (selectedTargetFile || initialValues?.targetFile || defaultTargetFile || targetFileOptions![0].value)
    : promptFileName;

  const selectedTargetOption = React.useMemo(
    () => targetFileOptions?.find((option) => option.value === effectiveTargetFile),
    [effectiveTargetFile, targetFileOptions],
  );

  React.useEffect(() => {
    if (!open) {
      return;
    }

    const nextValues: GlobalPromptConfigFormValues = {
      name: initialValues?.name || '',
      content: initialValues?.content || '',
    };
    if (hasTargetFileOptions) {
      nextValues.targetFile =
        initialValues?.targetFile || defaultTargetFile || targetFileOptions![0].value;
    }
    form.setFieldsValue(nextValues);
  }, [defaultTargetFile, form, hasTargetFileOptions, initialValues, open, targetFileOptions]);

  const handleSubmit = async () => {
    try {
      const values = await form.validateFields();
      setSaving(true);
      await onSuccess(values);
      form.resetFields();
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      title={initialValues?.id ? t('common.prompt.editConfig') : t('common.prompt.addConfig')}
      open={open}
      onCancel={onCancel}
      centered
      width={STANDARD_FORM_MODAL_WIDTH}
      footer={[
        <Button key="cancel" onClick={onCancel}>
          {t('common.cancel')}
        </Button>,
        <Button key="submit" type="primary" loading={saving} onClick={handleSubmit}>
          {t('common.save')}
        </Button>,
      ]}
    >
      <div className={styles.modalBody}>
        {initialValues?.id === LOCAL_CONFIG_ID && (
          <InlineNotice
            title={t('common.prompt.localConfigHint', { file: promptFileName })}
            type="warning"
            style={{ marginBottom: 16 }}
          />
        )}
        <Form
          form={form}
          layout="horizontal"
          labelCol={{ span: hasTargetFileOptions ? 3 : 2 }}
          wrapperCol={{ span: hasTargetFileOptions ? 21 : 22 }}
        >
          <Form.Item
            label={t('common.prompt.name')}
            name="name"
            rules={[
              { required: true, message: t('common.prompt.nameRequired') },
              { max: 100, message: t('common.prompt.nameTooLong') },
            ]}
          >
            <Input
              disabled={nameReadOnly}
              placeholder={t('common.prompt.namePlaceholder', { tool: toolName })}
            />
          </Form.Item>
          {hasTargetFileOptions && (
            <Form.Item
              label={t('common.prompt.targetFile')}
              name="targetFile"
              rules={[{ required: true }]}
              extra={
                selectedTargetOption?.hint ? (
                  <Text type="secondary" style={{ fontSize: 12 }}>
                    {selectedTargetOption.hint}
                  </Text>
                ) : undefined
              }
            >
              <Select
                options={targetFileOptions!.map((option) => ({
                  value: option.value,
                  label: option.label,
                }))}
              />
            </Form.Item>
          )}
          <Form.Item
            label={t('common.prompt.content')}
            name="content"
            rules={[{ required: true, message: t('common.prompt.contentRequired') }]}
          >
            <MarkdownEditor
              height={
                hasTargetFileOptions
                  ? PROMPT_EDITOR_MODAL_MULTI_TARGET_HEIGHT
                  : PROMPT_EDITOR_MODAL_HEIGHT
              }
              resizable={false}
              placeholder={t('common.prompt.contentPlaceholder', { file: effectiveTargetFile })}
            />
          </Form.Item>
        </Form>
      </div>
    </Modal>
  );
};

export default GlobalPromptConfigModal;
