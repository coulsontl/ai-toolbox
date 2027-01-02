import React from 'react';
import { Form, Input, Modal, Typography } from '@/ui';
import { useTranslation } from 'react-i18next';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import ProviderChannelPresetRow from '@/features/coding/shared/providerConfig/ProviderChannelPresetRow';
import {
  collectChannelPresetModels,
  resolveChannelPresetSelection,
} from '@/features/coding/shared/providerConfig/providerChannelPresets';
import { normalizeGatewayApiFormat } from '@/features/coding/shared/gateway/providerProtocol';
import {
  CUSTOM_PROVIDER_ENDPOINT_KEY,
  type GatewayProviderEndpointProfile,
} from '@/features/coding/shared/gateway/providerProfiles';
import type { WorkbuddyFamilyProviderView } from '@/types/workbuddyFamily';

const { Text } = Typography;

const LABEL_COL = { flex: '108px' };
const WRAPPER_COL = { flex: 'auto' };

/**
 * WorkBuddy / CodeBuddy only speak OpenAI Chat Completions, so built-in
 * channels on other protocols are not offered here.
 */
const isOpenAiChatPresetEndpoint = (endpoint: GatewayProviderEndpointProfile): boolean =>
  normalizeGatewayApiFormat(endpoint.apiFormat) === 'openai_chat';

export interface ModelsJsonProviderFormValues {
  /** Shown as the channel's title; written onto the first model entry. */
  vendor: string;
  /** Endpoint for every model of this channel. */
  baseUrl: string;
  apiKey?: string;
  /** The first model entry this channel starts with. */
  modelId: string;
  modelName?: string;
}

interface Props {
  open: boolean;
  saving?: boolean;
  /**
   * The channel whose connection is being rewritten.
   *
   * Present means edit mode: the endpoint and key apply to every entry of the
   * channel, and the "first model" fields are hidden — an existing channel
   * already has at least one model, and creating another from here would make
   * a rename-looking dialog silently add a row.
   */
  channel?: WorkbuddyFamilyProviderView | null;
  onCancel: () => void;
  onSubmit: (values: ModelsJsonProviderFormValues) => Promise<void> | void;
}

/**
 * Creates one channel, or rewrites an existing one's connection.
 *
 * `models.json` has no channel record: a channel is a *view* over model entries
 * grouped by `(endpoint, api key)` (`workbuddy_family/channel.rs`). So the only
 * way to create a channel is to write a first model entry that carries the
 * connection — which is why this form asks for one model id alongside the
 * endpoint. Everything else about that model (limits, capability switches) is
 * edited afterwards from the card, exactly like the second and third models.
 *
 * Editing works the same way in reverse: there is nothing to rename on disk, so
 * "edit" means writing the new endpoint/key/vendor onto every entry of the
 * group, which is what moves the channel.
 *
 * The top row offers the shared built-in channel presets (OpenAI Chat only):
 * picking one fills the Base URL and vendor, and on add the first model too.
 *
 * Deliberately no model capability switches here: this dialog is the SOP's
 * "添加供应商" step, and putting per-model options in it would recreate the
 * "add provider asks you to pick a model" problem this replaces.
 */
const ModelsJsonProviderFormModal: React.FC<Props> = ({
  open,
  saving = false,
  channel,
  onCancel,
  onSubmit,
}) => {
  const { t } = useTranslation();
  const [form] = Form.useForm<ModelsJsonProviderFormValues>();
  const editing = Boolean(channel);
  const [channelKey, setChannelKey] = React.useState<string>(CUSTOM_PROVIDER_ENDPOINT_KEY);
  // Last values the channel preset wrote, so a later preset switch may replace
  // them but a user-typed value is never overwritten.
  const autoFilledVendorRef = React.useRef('');
  const autoFilledModelIdRef = React.useRef('');
  const autoFilledModelNameRef = React.useRef('');
  const resetAutoFilledRefs = React.useCallback(() => {
    autoFilledVendorRef.current = '';
    autoFilledModelIdRef.current = '';
    autoFilledModelNameRef.current = '';
  }, []);

  // Refill on every open: the dialog is reused for add and for each channel's
  // edit, and `destroyOnHidden` only tears down the DOM, not this form instance.
  React.useEffect(() => {
    if (!open) {
      return;
    }
    setChannelKey(CUSTOM_PROVIDER_ENDPOINT_KEY);
    resetAutoFilledRefs();
    form.resetFields();
    if (channel) {
      form.setFieldsValue({
        vendor: channel.vendor,
        baseUrl: channel.baseUrl,
        apiKey: channel.apiKey,
      });
    }
  }, [open, channel, form, resetAutoFilledRefs]);

  const handleChannelPresetChange = (selectionKey: string) => {
    if (selectionKey === CUSTOM_PROVIDER_ENDPOINT_KEY) {
      setChannelKey(CUSTOM_PROVIDER_ENDPOINT_KEY);
      resetAutoFilledRefs();
      return;
    }

    const selection = resolveChannelPresetSelection(selectionKey);
    if (selection.isCustom || !selection.endpoint || !selection.profile) {
      setChannelKey(CUSTOM_PROVIDER_ENDPOINT_KEY);
      resetAutoFilledRefs();
      return;
    }

    const { endpoint, profile } = selection;
    setChannelKey(selectionKey);
    form.setFieldsValue({ baseUrl: endpoint.baseUrl });

    // Fill the vendor only while it is empty or still holds the previous
    // auto-filled preset label; a user-typed vendor is never overwritten.
    const currentVendor = String(form.getFieldValue('vendor') ?? '').trim();
    if (!currentVendor || currentVendor === autoFilledVendorRef.current) {
      form.setFieldsValue({ vendor: profile.label });
      autoFilledVendorRef.current = profile.label;
    }

    // Only a brand-new channel seeds the first model; an edit rewrites the
    // existing channel's connection and hides the first-model fields.
    if (editing) {
      return;
    }
    const { models, defaultModel } = collectChannelPresetModels(endpoint, profile);
    const presetModel = models.find((model) => model.id === defaultModel) ?? models[0];

    const currentModelId = String(form.getFieldValue('modelId') ?? '').trim();
    if (!currentModelId || currentModelId === autoFilledModelIdRef.current) {
      const nextModelId = presetModel?.id ?? '';
      form.setFieldsValue({ modelId: nextModelId });
      autoFilledModelIdRef.current = nextModelId;
    }

    const currentModelName = String(form.getFieldValue('modelName') ?? '').trim();
    if (!currentModelName || currentModelName === autoFilledModelNameRef.current) {
      const nextModelName = presetModel?.displayName || '';
      form.setFieldsValue({ modelName: nextModelName });
      autoFilledModelNameRef.current = nextModelName;
    }
  };

  const handleOk = async () => {
    const values = await form.validateFields();
    await onSubmit(values);
  };

  return (
    <Modal
      open={open}
      title={editing
        ? t('workbuddy.providerModal.editTitle', { name: channel?.name })
        : t('common.provider.add')}
      onCancel={onCancel}
      onOk={() => {
        void handleOk();
      }}
      // `loading` on okButtonProps also locks cancel; the caller keeps its own
      // spinner while saving.
      okButtonProps={{ disabled: saving }}
      width={STANDARD_FORM_MODAL_WIDTH}
      okText={t('common.save')}
      cancelText={t('common.cancel')}
      destroyOnHidden
    >
      <Text type="secondary" style={{ display: 'block', marginBottom: 16 }}>
        {editing
          ? t('workbuddy.providerModal.editIntro')
          : t('workbuddy.providerModal.intro')}
      </Text>
      <Form form={form} layout="horizontal" labelCol={LABEL_COL} wrapperCol={WRAPPER_COL}>
        <ProviderChannelPresetRow
          value={channelKey}
          onChange={handleChannelPresetChange}
          filterEndpoint={isOpenAiChatPresetEndpoint}
        />
        <Form.Item name="vendor" label={t('workbuddy.model.vendor')}>
          <Input placeholder="Acme" />
        </Form.Item>
        <Form.Item
          name="baseUrl"
          label={t('workbuddy.model.baseUrl')}
          rules={[{ required: true, message: t('common.required') }]}
        >
          <Input placeholder="https://api.example.com/v1" />
        </Form.Item>
        <Form.Item name="apiKey" label={t('workbuddy.model.apiKey')}>
          <Input.Password />
        </Form.Item>
        {!editing && (
          <>
            <Form.Item
              name="modelId"
              label={t('workbuddy.providerModal.firstModelId')}
              rules={[{ required: true, message: t('common.required') }]}
              extra={t('workbuddy.providerModal.firstModelIdHint')}
            >
              <Input placeholder="gpt-4.1" />
            </Form.Item>
            <Form.Item name="modelName" label={t('workbuddy.model.name')}>
              <Input />
            </Form.Item>
          </>
        )}
      </Form>
    </Modal>
  );
};

export default ModelsJsonProviderFormModal;
