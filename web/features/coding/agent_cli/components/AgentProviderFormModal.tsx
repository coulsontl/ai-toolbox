import React from 'react';
import { Form, Input, Modal, Select, Spin, Typography } from '@/ui';
import { useTranslation } from 'react-i18next';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import { useAppStore } from '@/stores';
import type {
  AgentApiFormat,
  AgentModel,
  AgentProvider,
  AgentProvidersConfig,
} from '@/services/pluginAgentsApi';
import ProviderFormSections from '@/features/coding/shared/providerConfig/ProviderFormSections';
import { normalizeGatewayApiFormat } from '@/features/coding/shared/gateway/providerProtocol';
import {
  CUSTOM_PROVIDER_ENDPOINT_KEY,
  CUSTOM_PROVIDER_PROFILE_ID,
  areGatewayProviderProfilesInitialized,
  findGatewayProviderEndpoint,
  findGatewayProviderProfile,
  getGatewayProviderProfileReferenceFromMeta,
  getGatewayProviderProfilesForTool,
  getGatewayProviderProfilesVersion,
  mergeGatewayProfileReferenceIntoMeta,
  parseGatewayProviderEndpointKey,
  subscribeGatewayProviderProfiles,
  toGatewayProviderEndpointKey,
  toGatewayProviderProfileReference,
  type GatewayProviderProfileReference,
} from '@/features/coding/shared/gateway/providerProfiles';
import {
  getBillingConfigFromMeta,
  mergeBillingConfigIntoMeta,
  type BillingConfigState,
  type GatewayProviderBillingMeta,
} from '@/features/coding/shared/providerBilling/billingConfigUtils';
import {
  getCustomHeadersFromMeta,
  mergeCustomHeadersIntoMeta,
  type CustomHeadersState,
  type GatewayProviderHeadersMeta,
} from '@/features/coding/shared/providerHeaders/customHeadersUtils';
import {
  getModelRewritesFromMeta,
  mergeModelRewritesIntoMeta,
  type GatewayProviderModelRewritesMeta,
  type ModelRewritesState,
} from '@/features/coding/shared/providerModelRewrites/modelRewritesUtils';
import {
  getSkipPrivacyFromMeta,
  mergeSkipPrivacyIntoMeta,
} from '@/features/coding/shared/providerSkipPrivacy/skipPrivacyUtils';
import {
  hasNonV1VersionPathSegment,
  isGatewayRequiredProfile,
  isRawFullUrlProvider,
} from '../utils/agentGatewayProxyNeed';
import {
  AGENT_PROVIDER_PROFILE_TOOL,
  API_FORMAT_VALUES,
  buildPresetAgentModels,
  gatewayApiFormatToAgentApiFormat,
  parseModelIds,
  resolveAgentProviderProfileSelection,
} from '../utils/agentProviderForm';
import styles from './AgentProviderFormModal.module.less';

const { Text } = Typography;

/**
 * Gateway-owned keys the dialog edits. `meta` also carries unrelated keys
 * (plugin references, provider profile data), so every merge helper only
 * touches its own subset.
 */
type AgentProviderMeta =
  & GatewayProviderBillingMeta
  & GatewayProviderHeadersMeta
  & GatewayProviderModelRewritesMeta;

export interface AgentProviderFormValues {
  name: string;
  baseUrl: string;
  apiKey: string;
  apiFormat: AgentApiFormat;
  providerEndpointKey?: string;
  providerProfileId?: string;
  providerEndpointId?: string;
  defaultModel?: string;
  modelIds: string;
  notes?: string;
  /** Merged billing / headers / rewrites; `null` clears the stored metadata. */
  meta?: Record<string, unknown> | null;
  /**
   * Only sent when creating a provider under `full` model management with a
   * built-in channel selected: the preset catalog seeds the new row's models.
   */
  presetModels?: AgentModel[];
  presetDefaultModel?: string;
}

export interface AgentProviderFormModalProps {
  open: boolean;
  provider?: AgentProvider | null;
  /** Copy opens the "add" flow with the source provider's values pre-filled. */
  isCopy?: boolean;
  /** `models.management === 'full'`: the card's model section owns the list. */
  modelManagement: boolean;
  /**
   * The manifest's provider interaction model. Billing / custom headers /
   * model rewrites are gateway metadata: `gateway_only` always writes them, and
   * `single_active` channels can also be routed through the local gateway
   * (protocol mismatch or plugin source), so both modes edit them. Only
   * `multi_catalog` has no per-provider gateway write path.
   */
  providerMode?: AgentProvidersConfig['mode'];
  /** Manifest `gateway.protocol`: the agent's native wire protocol. */
  gatewayProtocol?: string;
  /** Localized tool name used in the gateway protocol hint. */
  localizedToolName?: string;
  onCancel: () => void;
  onSubmit: (values: AgentProviderFormValues) => Promise<void>;
}

/**
 * The plugin agent provider dialog.
 *
 * It follows the same shape as every other coding provider form (§4.2.6 of the
 * onboarding SOP): the top fields stay here, while `ProviderFormSections` owns
 * the sections below them — the model list in the `modelMapping` slot and the
 * notes editor, which is a real field of `AgentProvider`. The gateway-owned
 * billing / headers / rewrites sections write into `provider.meta` and render
 * for `gateway_only` and `single_active`; the form reads their subset back on
 * open and merges only those keys on submit, so unrelated metadata is never
 * cleared. Service tiers stay off — an agent provider has no per-model tier
 * override surface.
 *
 * Built-in channel presets come from the shared gateway profile catalog (the
 * `codex` tool slice, same list as Codex). Picking one fills name / apiFormat /
 * baseUrl and seeds preset models for a new provider; the choice persists as
 * `meta.gatewayProfile` and is restored from that explicit reference only.
 *
 * The dialog only edits fields. Sync / fetch / connectivity live on the card
 * and its model section, so the user can run them without this form open.
 */
const AgentProviderFormModal: React.FC<AgentProviderFormModalProps> = ({
  open,
  provider = null,
  isCopy = false,
  modelManagement,
  providerMode = 'gateway_only',
  gatewayProtocol,
  localizedToolName,
  onCancel,
  onSubmit,
}) => {
  const { t } = useTranslation();
  const language = useAppStore((state) => state.language);
  const [form] = Form.useForm<AgentProviderFormValues>();
  const [submitting, setSubmitting] = React.useState(false);
  const [billingConfig, setBillingConfig] = React.useState<BillingConfigState>(
    () => getBillingConfigFromMeta(),
  );
  const [customHeaders, setCustomHeaders] = React.useState<CustomHeadersState>(
    () => getCustomHeadersFromMeta(),
  );
  const [modelRewrites, setModelRewrites] = React.useState<ModelRewritesState>(
    () => getModelRewritesFromMeta(),
  );
  const [skipPrivacy, setSkipPrivacy] = React.useState(false);
  /** Preset models staged for a new provider under `full` management. */
  const [seededPresetModels, setSeededPresetModels] = React.useState<{
    models: AgentModel[];
    defaultModel: string;
  } | null>(null);
  /** Last name value this session auto-filled from a channel preset. */
  const autoFilledNameRef = React.useRef<string | null>(null);
  /** Last `modelIds` text this session auto-filled from a channel preset. */
  const autoFilledModelIdsRef = React.useRef<string | null>(null);
  const gatewayProviderProfilesVersion = React.useSyncExternalStore(
    subscribeGatewayProviderProfiles,
    getGatewayProviderProfilesVersion,
    getGatewayProviderProfilesVersion,
  );

  const labelCol = { span: language === 'zh-CN' ? 4 : 6 };
  const wrapperCol = { span: 20 };
  // Gateway metadata belongs to the gateway write path. A `single_active`
  // channel can be applied directly or through the local gateway (protocol
  // mismatch / plugin source), so it keeps these sections; only `multi_catalog`
  // has no per-provider apply and therefore no gateway write path.
  const isGatewayMode = providerMode === 'gateway_only' || providerMode === 'single_active';
  // A new key per open session: the notes fold starts collapsed again, and a
  // copied provider's note is not carried over from the source's session.
  const notesResetKey = `${open ? 'open' : 'closed'}:${provider?.id ?? 'new'}:${isCopy ? 'copy' : 'normal'}`;

  const watchedModelIds = Form.useWatch('modelIds', form) ?? '';
  const watchedApiFormat = Form.useWatch('apiFormat', form) as AgentApiFormat | undefined;
  const watchedBaseUrl = Form.useWatch('baseUrl', form) as string | undefined;
  const selectedProviderProfileId = Form.useWatch('providerProfileId', form) as
    | string
    | undefined;
  const selectedIsCustomProviderProfile =
    (selectedProviderProfileId || CUSTOM_PROVIDER_PROFILE_ID) === CUSTOM_PROVIDER_PROFILE_ID;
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
  const providerEndpointOptions = React.useMemo(
    () => [
      {
        value: CUSTOM_PROVIDER_ENDPOINT_KEY,
        label: t('agentCli.providerProfileCustom'),
      },
      ...getGatewayProviderProfilesForTool(AGENT_PROVIDER_PROFILE_TOOL).flatMap((profile) => {
        const endpoints = profile.tools[AGENT_PROVIDER_PROFILE_TOOL]?.endpoints || [];
        return endpoints.map((endpoint) => ({
          value: toGatewayProviderEndpointKey(profile.id, endpoint.id),
          label: `${profile.label} / ${endpoint.label}`,
        }));
      }),
    ],
    // The catalog version is the refresh signal for the remote/cached profile list.
    [gatewayProviderProfilesVersion, t],
  );

  // `single_active` can apply a matching protocol directly; a mismatch routes
  // through the local gateway so the hint explains that conversion. Channels
  // the direct projection cannot serve (Copilot, raw full URLs and, for chat
  // agents, non-`/v1` version paths) also need the gateway hint even when the
  // wire protocol matches.
  const normalizedGatewayProtocol = normalizeGatewayApiFormat(gatewayProtocol);
  const effectiveApiFormat = watchedApiFormat ?? provider?.apiFormat ?? 'openai_chat';
  const effectiveBaseUrl = watchedBaseUrl ?? provider?.baseUrl ?? '';
  const apiFormatMismatch = normalizedGatewayProtocol !== null
    && normalizeGatewayApiFormat(effectiveApiFormat) !== normalizedGatewayProtocol;
  const providerMeta = provider?.meta ?? undefined;
  const channelNeedsGatewayAdaptation =
    isGatewayRequiredProfile(
      selectedIsCustomProviderProfile
        ? providerMeta
        : { gatewayProfile: { profileId: selectedProviderProfileId } },
    )
    || isRawFullUrlProvider(effectiveBaseUrl, providerMeta)
    || (
      normalizedGatewayProtocol === 'openai_chat'
      && hasNonV1VersionPathSegment(effectiveBaseUrl)
    );
  const showApiFormatGatewayHint =
    open
    && providerMode === 'single_active'
    && (apiFormatMismatch || channelNeedsGatewayAdaptation);

  React.useEffect(() => {
    if (!open) {
      return;
    }
    form.resetFields();
    autoFilledNameRef.current = null;
    autoFilledModelIdsRef.current = null;
    setSeededPresetModels(null);

    if (!provider) {
      form.setFieldsValue({
        providerEndpointKey: CUSTOM_PROVIDER_ENDPOINT_KEY,
        providerProfileId: CUSTOM_PROVIDER_PROFILE_ID,
        providerEndpointId: undefined,
        name: '',
        baseUrl: '',
        apiKey: '',
        apiFormat: 'openai_chat',
        defaultModel: undefined,
        modelIds: '',
        notes: '',
      });
      setBillingConfig(getBillingConfigFromMeta());
      setCustomHeaders(getCustomHeadersFromMeta());
      setModelRewrites(getModelRewritesFromMeta());
      setSkipPrivacy(false);
      return;
    }

    // Only an explicit `meta.gatewayProfile` reference restores a built-in
    // channel; a custom provider stays custom even if its format matches one.
    const selection = resolveAgentProviderProfileSelection(provider.meta);
    const apiFormat = selection.endpoint
      ? gatewayApiFormatToAgentApiFormat(selection.endpoint.apiFormat, provider.apiFormat)
      : provider.apiFormat;
    form.setFieldsValue({
      providerEndpointKey: selection.endpointKey,
      providerProfileId: selection.providerProfileId,
      providerEndpointId: selection.providerEndpointId,
      name: provider.name,
      baseUrl: provider.baseUrl,
      apiKey: provider.apiKey,
      apiFormat,
      defaultModel: provider.defaultModel || undefined,
      modelIds: provider.models.map((model) => model.id).join('\n'),
      notes: provider.notes ?? '',
    });
    // Gateway sections only read their own keys; unknown keys stay untouched
    // in `meta` and are spread back by the merge helpers on submit.
    const meta = provider.meta as AgentProviderMeta | null | undefined;
    setBillingConfig(getBillingConfigFromMeta(meta ?? undefined));
    setCustomHeaders(getCustomHeadersFromMeta(meta));
    setModelRewrites(getModelRewritesFromMeta(meta));
    setSkipPrivacy(getSkipPrivacyFromMeta(meta));
  }, [form, isCopy, open, provider]);

  // The profile catalog can finish loading (cache / remote refresh) after the
  // dialog opened. Until the user touches the channel or protocol selects,
  // re-resolve the stored reference so an edit never stays on Custom and
  // clears the saved `meta.gatewayProfile` on submit. Touching `apiFormat`
  // also blocks this: the user is deliberately configuring a custom channel.
  React.useEffect(() => {
    if (
      !open
      || !provider
      || form.isFieldTouched('providerEndpointKey')
      || form.isFieldTouched('apiFormat')
    ) {
      return;
    }
    const selection = resolveAgentProviderProfileSelection(provider.meta);
    if (!selection.endpoint) {
      return;
    }
    form.setFieldsValue({
      providerEndpointKey: selection.endpointKey,
      providerProfileId: selection.providerProfileId,
      providerEndpointId: selection.providerEndpointId,
      apiFormat: gatewayApiFormatToAgentApiFormat(
        selection.endpoint.apiFormat,
        provider.apiFormat,
      ),
    });
  }, [form, gatewayProviderProfilesVersion, open, provider]);

  const handleProviderEndpointChange = (selectionKey: string) => {
    const { providerProfileId, providerEndpointId } =
      parseGatewayProviderEndpointKey(selectionKey);

    if (providerProfileId === CUSTOM_PROVIDER_PROFILE_ID) {
      setSeededPresetModels(null);
      form.setFieldsValue({
        providerEndpointKey: CUSTOM_PROVIDER_ENDPOINT_KEY,
        providerProfileId: CUSTOM_PROVIDER_PROFILE_ID,
        providerEndpointId: undefined,
        apiFormat: form.getFieldValue('apiFormat') || 'openai_chat',
      });
      return;
    }

    const endpoint = findGatewayProviderEndpoint(
      providerProfileId,
      AGENT_PROVIDER_PROFILE_TOOL,
      providerEndpointId,
    );
    if (!endpoint) {
      return;
    }

    const nextApiFormat = gatewayApiFormatToAgentApiFormat(endpoint.apiFormat);
    form.setFieldsValue({
      providerEndpointKey: toGatewayProviderEndpointKey(providerProfileId, endpoint.id),
      providerProfileId,
      providerEndpointId: endpoint.id,
      apiFormat: nextApiFormat,
      baseUrl: endpoint.baseUrl,
    });

    const profile = findGatewayProviderProfile(providerProfileId);
    // Fill the name only while it is empty or still holds the previous
    // auto-filled preset label; a user-typed custom name is never overwritten.
    const currentName = String(form.getFieldValue('name') ?? '').trim();
    if (profile && (!currentName || currentName === autoFilledNameRef.current)) {
      form.setFieldValue('name', profile.label);
      autoFilledNameRef.current = profile.label;
    }

    if (modelManagement && !provider) {
      setSeededPresetModels(buildPresetAgentModels(endpoint, nextApiFormat, profile));
      return;
    }

    if (!modelManagement) {
      const preset = buildPresetAgentModels(endpoint, nextApiFormat, profile);
      if (preset.models.length > 0) {
        const modelIdsText = preset.models.map((model) => model.id).join('\n');
        form.setFieldsValue({
          modelIds: modelIdsText,
          defaultModel: preset.defaultModel || preset.models[0]?.id || undefined,
        });
        autoFilledModelIdsRef.current = modelIdsText;
      } else {
        // An empty channel must not leave the previous channel's auto-filled
        // models behind; user-edited model text is preserved.
        const currentModelIds = String(form.getFieldValue('modelIds') ?? '');
        if (currentModelIds && currentModelIds === autoFilledModelIdsRef.current) {
          form.setFieldsValue({
            modelIds: '',
            defaultModel: undefined,
          });
          autoFilledModelIdsRef.current = null;
        }
      }
    }
  };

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

    const selectedEndpoint = values.providerProfileId
      && values.providerProfileId !== CUSTOM_PROVIDER_PROFILE_ID
      ? findGatewayProviderEndpoint(
          values.providerProfileId,
          AGENT_PROVIDER_PROFILE_TOOL,
          values.providerEndpointId,
        )
      : undefined;
    // Cold start: the profile catalog may not have loaded yet, so an edit that
    // the user never touched must keep the stored `meta.gatewayProfile` instead
    // of treating the unresolved selection as Custom and clearing it.
    const keepStoredGatewayProfile =
      Boolean(provider)
      && !areGatewayProviderProfilesInitialized()
      && !form.isFieldTouched('providerEndpointKey')
      && !form.isFieldTouched('apiFormat');
    const gatewayProfile: GatewayProviderProfileReference | undefined =
      keepStoredGatewayProfile
        ? getGatewayProviderProfileReferenceFromMeta(provider?.meta)
        : selectedEndpoint
          ? toGatewayProviderProfileReference(
              AGENT_PROVIDER_PROFILE_TOOL,
              values.providerProfileId || '',
              selectedEndpoint.id,
            )
          : undefined;

    // Chain the subset merges so each helper only rewrites its own keys.
    // `mergeGatewayProfileReferenceIntoMeta` manages only the channel reference
    // (it never receives `apiFormat`): selecting a built-in channel writes
    // `meta.gatewayProfile`, and switching back to custom removes it. `null`
    // (rather than `undefined`) tells the backend to clear the metadata when
    // the user emptied every gateway section. Skip-privacy is gateway-only
    // metadata, so a mode without a gateway write path leaves it untouched.
    const gatewayMeta = mergeModelRewritesIntoMeta(
      mergeCustomHeadersIntoMeta(
        mergeBillingConfigIntoMeta(
          mergeGatewayProfileReferenceIntoMeta(provider?.meta ?? undefined, gatewayProfile),
          billingConfig,
        ),
        customHeaders,
      ),
      modelRewrites,
    );
    const meta = isGatewayMode
      ? mergeSkipPrivacyIntoMeta(gatewayMeta, skipPrivacy)
      : gatewayMeta;
    const submitted: AgentProviderFormValues = {
      ...values,
      meta: (meta ?? null) as Record<string, unknown> | null,
    };
    if (modelManagement && !provider && seededPresetModels) {
      submitted.presetModels = seededPresetModels.models;
      submitted.presetDefaultModel = seededPresetModels.defaultModel;
    }
    setSubmitting(true);
    try {
      await onSubmit(submitted);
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
      width={STANDARD_FORM_MODAL_WIDTH}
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
            label={t('agentCli.providerProfile')}
            required
            extra={
              <>
                <Text type="secondary" style={{ fontSize: 12 }}>
                  {modelManagement
                    ? t('agentCli.providerProfileHelp')
                    : t('agentCli.providerProfileHelpLegacy')}
                </Text>
                {showApiFormatGatewayHint ? (
                  <div>
                    <Text type="warning" style={{ fontSize: 12 }}>
                      {channelNeedsGatewayAdaptation && !apiFormatMismatch
                        ? t('agentCli.channelNeedsGatewayHint')
                        : t('agentCli.apiFormatNeedsGatewayHint', {
                            tool: localizedToolName ?? '',
                          })}
                    </Text>
                  </div>
                ) : null}
              </>
            }
          >
            <div className={styles.providerProfileRow}>
              <Form.Item
                name="providerEndpointKey"
                noStyle
                rules={[{ required: true }]}
              >
                <Select
                  showSearch
                  optionFilterProp="label"
                  options={providerEndpointOptions}
                  onChange={handleProviderEndpointChange}
                />
              </Form.Item>
              <Form.Item
                name="apiFormat"
                noStyle
                rules={[{ required: true }]}
              >
                <Select
                  options={apiFormatOptions}
                  disabled={!selectedIsCustomProviderProfile}
                />
              </Form.Item>
            </div>
          </Form.Item>
          <Form.Item name="providerProfileId" hidden initialValue={CUSTOM_PROVIDER_PROFILE_ID}>
            <Input />
          </Form.Item>
          <Form.Item name="providerEndpointId" hidden>
            <Input />
          </Form.Item>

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

          <ProviderFormSections
            editable
            showBilling={isGatewayMode}
            billing={billingConfig}
            onBillingChange={setBillingConfig}
            showCustomHeaders={isGatewayMode}
            customHeaders={customHeaders}
            onCustomHeadersChange={setCustomHeaders}
            showModelRewrites={isGatewayMode}
            modelRewrites={modelRewrites}
            onModelRewritesChange={setModelRewrites}
            showModelServiceTiers={false}
            showSkipPrivacy={isGatewayMode}
            skipPrivacy={skipPrivacy}
            onSkipPrivacyChange={setSkipPrivacy}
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
