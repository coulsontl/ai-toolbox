import React from 'react';
import { Modal, Form, Input, Select, Space, Button, message, Typography, Switch } from 'antd';
import InlineNotice from '@/components/common/InlineNotice';
import {
  CloudDownloadOutlined,
  EyeInvisibleOutlined,
  EyeOutlined,
} from '@ant-design/icons';
import { Sparkles } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { invoke } from '@tauri-apps/api/core';
import { useAppStore } from '@/stores';
import type { CodexAuxiliaryModelRoute, CodexAuxiliaryTask, CodexApiFormat, CodexCatalogModel, CodexProvider, CodexProviderFormValues, CodexRequiresOpenaiAuthModeSelection, CodexSettingsConfig, GatewayProviderMeta } from '@/types/codex';
import { fetchCodexOfficialModels } from '@/services/codexApi';
import { readCurrentOpenCodeProviders } from '@/services/opencodeApi';
import type { FetchedModel, FetchModelsResponse } from '@/components/common/FetchModelsModal/types';
import ImeSafeAutoComplete from '@/components/common/ImeSafeAutoComplete';
import ImeSafeInput from '@/components/common/ImeSafeInput';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import ProviderConfigCollapse from '@/features/coding/shared/providerConfig/ProviderConfigCollapse';
import ProviderFormSections from '@/features/coding/shared/providerConfig/ProviderFormSections';
import { useGatewaySupportedCliKeys } from '@/features/coding/shared/gateway/useGatewaySupportedCliKeys';
import {
  getBillingConfigFromMeta,
  mergeBillingConfigIntoMeta,
} from '@/features/coding/shared/providerBilling/billingConfigUtils';
import {
  getCustomHeadersFromMeta,
  getEffectiveCustomHeaders,
  mergeCustomHeadersIntoMeta,
} from '@/features/coding/shared/providerHeaders/customHeadersUtils';
import {
  getModelRewritesFromMeta,
  mergeModelRewritesIntoMeta,
  type ModelRewritesState,
} from '@/features/coding/shared/providerModelRewrites/modelRewritesUtils';
import {
  getServiceTierOverridesFromMeta,
  mergeServiceTierOverridesIntoMeta,
  type ServiceTierOverridesState,
} from '@/features/coding/shared/providerServiceTiers/serviceTierOverridesUtils';
import {
  getSkipPrivacyFromMeta,
  mergeSkipPrivacyIntoMeta,
} from '@/features/coding/shared/providerSkipPrivacy/skipPrivacyUtils';
import {
  CUSTOM_PROVIDER_ENDPOINT_KEY,
  CUSTOM_PROVIDER_PROFILE_ID,
  findGatewayProviderEndpoint,
  findGatewayProviderProfile,
  getGatewayProviderProfilesForTool,
  getGatewayProviderProfilesVersion,
  inferGatewayProviderEndpointSelection,
  mergeGatewayProfileReferenceIntoMeta,
  parseGatewayProviderEndpointKey,
  subscribeGatewayProviderProfiles,
  toGatewayProviderEndpointKey,
  toGatewayProviderProfileReference,
  type GatewayProviderEndpointProfile,
  type GatewayProviderProfileReference,
} from '@/features/coding/shared/gateway/providerProfiles';
import {
  extractCodexBaseUrl,
  extractCodexModel,
} from '@/utils/codexConfigUtils';
import TomlEditor from '@/components/common/TomlEditor';
import { getDefaultModelsApiType } from '@/components/common/FetchModelsModal/request';
import { parse as parseToml } from 'smol-toml';
import { useCodexConfigState, type CodexAuxiliaryModelsState } from '../hooks/useCodexConfigState';
import { reconcileCodexAutoReviewModelOverride } from '../utils/codexCatalogModels';
import {
  normalizeCodexModelDiscoveryEnabled,
  normalizeCodexRequiresOpenaiAuthMode,
  readCodexModelDiscoveryEnabled,
} from '../utils/codexSettingsConfig';
import {
  patchCodexMemoriesModels,
  readCodexMemoriesModels,
  type CodexMemoriesUnsupportedShape,
} from '../utils/codexMemoriesModels';
import { codexApiFormatNeedsGatewayProxy } from '../utils/codexGatewayProxyNeed';
import { CODEX_LOCAL_PROVIDER_ID } from '../utils/localProvider';
import {
  codexReasoningPassthroughApplies,
  readCodexPreserveReasoningEffort,
  withCodexPreserveReasoningEffort,
} from '../utils/codexReasoningPassthrough';
import {
  codexResponsesToolProfileApplies,
  codexResponsesToolProfileOverride,
  defaultCodexResponsesToolProfile,
  resolveCodexResponsesToolProfile,
  withCodexResponsesToolProfile,
} from '../utils/codexResponsesToolProfile';
import styles from './CodexProviderFormModal.module.less';

const { Text } = Typography;

/**
 * Three-way `requires_openai_auth` override (issue #394). `auto` normalizes to
 * an absent key at persist time, so it stays the default for existing providers.
 */
const REQUIRES_OPENAI_AUTH_MODE_OPTIONS: ReadonlyArray<{
  value: CodexRequiresOpenaiAuthModeSelection;
  labelKey: string;
}> = [
  { value: 'auto', labelKey: 'codex.provider.requiresOpenaiAuthAuto' },
  { value: 'keep', labelKey: 'codex.provider.requiresOpenaiAuthKeep' },
  { value: 'strip', labelKey: 'codex.provider.requiresOpenaiAuthStrip' },
];

/** 渠道级辅助任务；缺键表示“自动”，表单里以 `auto` 呈现。 */
const AUXILIARY_TASK_ROWS: ReadonlyArray<{
  task: CodexAuxiliaryTask;
  labelKey: string;
}> = [
  { task: 'title', labelKey: 'codex.provider.auxiliaryTaskTitle' },
  { task: 'description', labelKey: 'codex.provider.auxiliaryTaskDescription' },
  { task: 'summary', labelKey: 'codex.provider.auxiliaryTaskSummary' },
  { task: 'prediction', labelKey: 'codex.provider.auxiliaryTaskPrediction' },
  { task: 'memory', labelKey: 'codex.provider.auxiliaryTaskMemory' },
];

type AuxiliaryModeSelection = 'auto' | 'main' | 'model';

const MEMORIES_UNSUPPORTED_MESSAGE_KEYS: Record<CodexMemoriesUnsupportedShape, string> = {
  inline_table: 'codex.provider.nativeMemoriesUnsupportedInline',
  dotted_keys: 'codex.provider.nativeMemoriesUnsupportedDotted',
  invalid_toml: 'codex.provider.nativeMemoriesUnsupportedInvalid',
  multiline_value: 'codex.provider.nativeMemoriesUnsupportedMultiline',
};

/**
 * Shared matcher for every model-id AutoComplete. Options render as
 * `display name (model-id)`, so matching only `value` would hide rows whose
 * display name is what the user typed.
 */
const filterModelOption = (
  inputValue: string,
  option?: { label?: React.ReactNode; value?: unknown },
): boolean => {
  const needle = inputValue.toLowerCase();
  return String(option?.label ?? '').toLowerCase().includes(needle)
    || String(option?.value ?? '').toLowerCase().includes(needle);
};

const CODEX_OFFICIAL_FALLBACK_MODELS: FetchedModel[] = [
  { id: 'gpt-5.2', name: 'GPT 5.2' },
  { id: 'gpt-5.3-codex', name: 'GPT 5.3 Codex' },
  { id: 'gpt-5.3-codex-spark', name: 'GPT 5.3 Codex Spark' },
  { id: 'gpt-5.4', name: 'GPT 5.4' },
  { id: 'gpt-5.4-mini', name: 'GPT 5.4 Mini' },
  { id: 'gpt-5.5', name: 'GPT 5.5' },
  { id: 'codex-auto-review', name: 'Codex Auto Review' },
  { id: 'gpt-image-2', name: 'GPT Image 2' },
].map((model) => ({
  ...model,
  ownedBy: 'openai',
  created: undefined,
}));

const DEFAULT_CODEX_API_FORMAT: CodexApiFormat = 'openai_responses';
const OFFICIAL_PROVIDER_ENDPOINT_KEY = '__official__:';

function normalizeCodexApiFormat(value?: string): CodexApiFormat {
  if (value === 'openai_chat' || value === 'anthropic_messages' || value === 'gemini_native') {
    return value;
  }
  return DEFAULT_CODEX_API_FORMAT;
}

function mergeGatewayMetaIntoProviderMeta(
  meta: GatewayProviderMeta | undefined,
  gatewayProfile: GatewayProviderProfileReference | undefined,
  apiFormat: CodexApiFormat | undefined,
): GatewayProviderMeta | undefined {
  return mergeGatewayProfileReferenceIntoMeta(meta, gatewayProfile, apiFormat);
}

function getEndpointCatalogModels(endpoint?: GatewayProviderEndpointProfile): CodexCatalogModel[] {
  if (!Array.isArray(endpoint?.modelCatalog?.models)) {
    return [];
  }

  return endpoint.modelCatalog.models
    .map((item) => ({
      model: item.model?.trim() || '',
      displayName: item.displayName?.trim() || undefined,
      contextWindow: item.contextWindow,
      supportsImage: item.supportsImage,
      vision: item.vision,
      attachment: item.attachment,
      modalities: item.modalities,
    }))
    .filter((item) => item.model);
}

function getUniqueClaudeRoleModels(endpoint?: GatewayProviderEndpointProfile): string[] {
  const seenModels = new Set<string>();
  const roleModels = [
    endpoint?.models?.primary,
    endpoint?.models?.sonnet,
    endpoint?.models?.opus,
    endpoint?.models?.haiku,
    endpoint?.model,
  ];

  return roleModels
    .map((model) => model?.trim() || '')
    .filter((model) => {
      if (!model || seenModels.has(model)) {
        return false;
      }
      seenModels.add(model);
      return true;
    });
}

function getSiblingCatalogModel(
  profileId: string | null | undefined,
  model: string,
): CodexCatalogModel | undefined {
  const profile = findGatewayProviderProfile(profileId);
  const codexEndpoints = profile?.tools.codex?.endpoints || [];

  return codexEndpoints
    .flatMap((endpoint) => getEndpointCatalogModels(endpoint))
    .find((catalogModel) => catalogModel.model === model);
}

function getDerivedAnthropicCatalogModels(
  profileId: string | null | undefined,
  endpoint?: GatewayProviderEndpointProfile,
): CodexCatalogModel[] {
  if (!endpoint || normalizeCodexApiFormat(endpoint.apiFormat) !== 'anthropic_messages') {
    return [];
  }

  const claudeEndpoint = findGatewayProviderEndpoint(profileId, 'claude', endpoint.id)
    ?? findGatewayProviderEndpoint(profileId, 'claude');

  return getUniqueClaudeRoleModels(claudeEndpoint).map((model) => {
    const siblingCatalogModel = getSiblingCatalogModel(profileId, model);
    return {
      model,
      displayName: siblingCatalogModel?.displayName || model,
      contextWindow: siblingCatalogModel?.contextWindow,
    };
  });
}

function getCodexEndpointCatalogModels(
  profileId: string | null | undefined,
  endpoint?: GatewayProviderEndpointProfile,
): CodexCatalogModel[] {
  const endpointCatalogModels = getEndpointCatalogModels(endpoint);
  if (endpointCatalogModels.length > 0) {
    return endpointCatalogModels;
  }
  return getDerivedAnthropicCatalogModels(profileId, endpoint);
}

// TomlEditor 与 antd Form.Item 集成的包装组件
interface TomlEditorFormItemProps {
  value?: string;
  onChange?: (value: string) => void;
  placeholder?: string;
}

// 用于追踪 TOML 是否有效（在提交时验证）
const tomlValidityRef = { current: true };

const TomlEditorFormItem: React.FC<TomlEditorFormItemProps> = ({
  value = '',
  onChange,
  placeholder,
}) => {
  return (
    <TomlEditor
      value={value}
      onChange={(newValue) => {
        // 验证 TOML 有效性
        try {
          if (newValue.trim()) {
            parseToml(newValue);
          }
          tomlValidityRef.current = true;
        } catch {
          tomlValidityRef.current = false;
        }
        
        // 始终调用 onChange，保持编辑器内容
        if (onChange) {
          onChange(newValue);
        }
      }}
      height={220}
      placeholder={placeholder}
    />
  );
};

// 验证 TOML 有效性的规则（仅在提交时验证）
const validateTomlRule = (message: string) => ({
  validator: () => {
    if (!tomlValidityRef.current) {
      return Promise.reject(new Error(message));
    }
    return Promise.resolve();
  },
});

// OpenCode provider display type
interface OpenCodeProviderDisplay {
  id: string;
  name: string;
  baseUrl: string | undefined;
  apiKey?: string;
  models: { id: string; name: string }[];
}

interface CodexProviderFormModalProps {
  open: boolean;
  provider?: CodexProvider | null;
  isCopy?: boolean;
  mode?: 'manual' | 'import';
  onCancel: () => void;
  onSubmit: (values: CodexProviderFormValues) => Promise<void>;
  /**
   * Global "keep official login when switching" flag. While it is on, Codex
   * authenticates with the provider bearer token, so `requires_openai_auth` has
   * to stay stripped — the override below is disabled rather than silently
   * ignored (issue #394).
   */
  preserveOfficialAuthOnSwitch?: boolean;
}

const CodexProviderFormModal: React.FC<CodexProviderFormModalProps> = ({
  open,
  provider,
  isCopy = false,
  mode = 'manual',
  onCancel,
  onSubmit,
  preserveOfficialAuthOnSwitch = false,
}) => {
  const { t } = useTranslation();
  const language = useAppStore((state) => state.language);
  const [form] = Form.useForm();
  const [loading, setLoading] = React.useState(false);
  const [showApiKey, setShowApiKey] = React.useState(false);

  const labelCol = { span: language === 'zh-CN' ? 4 : 6 };
  const wrapperCol = { span: 20 };
  const sectionWrapperCol = { span: 24 };
  const notesCollapseResetKey = `${open ? 'open' : 'closed'}:${mode}:${provider?.id ?? 'new'}:${isCopy ? 'copy' : 'normal'}`;

  // OpenCode import related state
  const [openCodeProviders, setOpenCodeProviders] = React.useState<OpenCodeProviderDisplay[]>([]);
  const [selectedProvider, setSelectedProvider] = React.useState<OpenCodeProviderDisplay | null>(null);
  const [availableModels, setAvailableModels] = React.useState<{ id: string; name: string }[]>([]);
  const [loadingProviders, setLoadingProviders] = React.useState(false);
  const [processedBaseUrl, setProcessedBaseUrl] = React.useState<string>('');
  const [fetchedModels, setFetchedModels] = React.useState<FetchedModel[]>([]);
  const [loadingModels, setLoadingModels] = React.useState(false);
  const modelFetchSequence = React.useRef(0);
  const [modelPickerSearch, setModelPickerSearch] = React.useState('');
  const [modelFetchStatus, setModelFetchStatus] = React.useState<'idle' | 'empty' | 'error'>('idle');
  // 当前表单的 baseUrl（仅用于辅助匹配 OpenCode 导入候选）
  const [currentBaseUrl, setCurrentBaseUrl] = React.useState<string>('');
  const [billingConfig, setBillingConfig] = React.useState(() => getBillingConfigFromMeta(provider?.meta));
  const [customHeaders, setCustomHeaders] = React.useState(() => getCustomHeadersFromMeta(provider?.meta));
  const [modelRewrites, setModelRewrites] = React.useState<ModelRewritesState>(() => getModelRewritesFromMeta(provider?.meta));
  const [modelServiceTiers, setModelServiceTiers] = React.useState<ServiceTierOverridesState>(() => getServiceTierOverridesFromMeta(provider?.meta));
  const [skipPrivacy, setSkipPrivacy] = React.useState(() => getSkipPrivacyFromMeta(provider?.meta));
  const gatewayProviderProfilesVersion = React.useSyncExternalStore(
    subscribeGatewayProviderProfiles,
    getGatewayProviderProfilesVersion,
    getGatewayProviderProfilesVersion,
  );
  const apiFormatOptions = React.useMemo(() => [
    {
      value: 'openai_responses',
      label: t('codex.provider.apiFormatOpenAIResponses'),
    },
    {
      value: 'openai_chat',
      label: t('codex.provider.apiFormatOpenAIChat'),
    },
    {
      value: 'anthropic_messages',
      label: t('codex.provider.apiFormatAnthropicMessages'),
    },
    {
      value: 'gemini_native',
      label: t('codex.provider.apiFormatGeminiNative'),
    },
  ], [t]);

  const isEdit = !!provider && !isCopy;
  const canSelectProviderCategory = !provider && mode === 'manual';

  // 使用新的配置状态管理 Hook
  const {
    codexApiKey,
    codexBaseUrl,
    codexModel,
    codexConfig,
    codexCatalogModels,
    codexAuxiliaryModels,
    codexAutoReviewModelOverride,
    providerCategory,
    handleApiKeyChange,
    handleBaseUrlChange,
    handleModelChange,
    handleConfigChange,
    handleProviderCategoryChange,
    setCodexCatalogModels,
    setCodexAuxiliaryModels,
    setCodexAutoReviewModelOverride,
    setCodexModelDiscoveryEnabled,
    resetFromSettingsConfig,
    getFinalSettingsConfig,
  } = useCodexConfigState({
    initialData: provider ? { settingsConfig: provider.settingsConfig } : undefined,
  });
  const lockedProviderCategory = provider?.category === 'official' ? 'official' : 'custom';
  const activeProviderCategory = canSelectProviderCategory ? providerCategory : lockedProviderCategory;
  const isOfficialMode = activeProviderCategory === 'official';
  const watchOptions = React.useMemo(() => ({ form, preserve: true }), [form]);
  const selectedApiFormat = Form.useWatch('apiFormat', watchOptions) as CodexApiFormat | undefined;
  const watchedModelDiscoveryEnabled = Form.useWatch('modelDiscoveryEnabled', watchOptions) as boolean | undefined;
  const modelDiscoveryEnabled = watchedModelDiscoveryEnabled === true;
  const watchedDefaultModel = Form.useWatch('model', watchOptions) as string | undefined;
  const defaultModel = (watchedDefaultModel || codexModel || '').trim();

  const memoriesModels = React.useMemo(
    () => readCodexMemoriesModels(codexConfig),
    [codexConfig],
  );
  const [auxiliaryExpanded, setAuxiliaryExpanded] = React.useState(false);
  React.useEffect(() => {
    if (Object.keys(codexAuxiliaryModels).length > 0) {
      setAuxiliaryExpanded(true);
    }
  }, [codexAuxiliaryModels]);

  const [memoriesDraft, setMemoriesDraft] = React.useState({
    extractModel: '',
    consolidationModel: '',
  });
  React.useEffect(() => {
    setMemoriesDraft({
      extractModel: memoriesModels.extractModel ?? '',
      consolidationModel: memoriesModels.consolidationModel ?? '',
    });
  }, [memoriesModels.extractModel, memoriesModels.consolidationModel]);

  const handleMemoriesModelChange = React.useCallback(
    (key: 'extractModel' | 'consolidationModel', value: string) => {
      const nextDraft = { ...memoriesDraft, [key]: value };
      setMemoriesDraft(nextDraft);
      const currentConfig =
        (form.getFieldValue('configToml') as string | undefined) ?? codexConfig;
      const result = patchCodexMemoriesModels(currentConfig, nextDraft);
      if (!result.changed) {
        return;
      }
      form.setFieldValue('configToml', result.nextToml);
      handleConfigChange(result.nextToml);
    },
    [codexConfig, form, handleConfigChange, memoriesDraft],
  );

  const updateAuxiliaryRoute = React.useCallback(
    (task: CodexAuxiliaryTask, route: CodexAuxiliaryModelRoute | null) => {
      setCodexAuxiliaryModels((previous) => {
        const next: CodexAuxiliaryModelsState = { ...previous };
        if (route) {
          next[task] = route;
        } else {
          delete next[task];
        }
        return next;
      });
    },
    [setCodexAuxiliaryModels],
  );

  const handleAuxiliaryModeChange = React.useCallback(
    (task: CodexAuxiliaryTask, mode: AuxiliaryModeSelection) => {
      if (mode === 'auto') {
        updateAuxiliaryRoute(task, null);
        return;
      }
      if (mode === 'main') {
        updateAuxiliaryRoute(task, { mode: 'main' });
        return;
      }
      // 指定模型：从其他模式切入时以当前默认模型为起点，避免空值。
      updateAuxiliaryRoute(task, { mode: 'model', model: defaultModel });
    },
    [defaultModel, updateAuxiliaryRoute],
  );

  const handleAuxiliaryModelChange = React.useCallback(
    (task: CodexAuxiliaryTask, model: string) => {
      updateAuxiliaryRoute(task, { mode: 'model', model });
    },
    [updateAuxiliaryRoute],
  );
  const modelsSdkType = selectedApiFormat === 'anthropic_messages'
    ? '@ai-sdk/anthropic'
    : selectedApiFormat === 'gemini_native' ? '@ai-sdk/google' : '@ai-sdk/openai';
  // A result belongs to this editor session and connection, never the next one.
  // Tauri invokes cannot be aborted, so invalidate both results and notifications.
  React.useEffect(() => {
    modelFetchSequence.current += 1;
    setFetchedModels([]);
    setLoadingModels(false);
    setModelPickerSearch('');
    setModelFetchStatus('idle');
    return () => { modelFetchSequence.current += 1; };
  }, [open, provider, mode, isCopy, isOfficialMode, codexBaseUrl, codexApiKey, modelsSdkType]);

  const selectedProviderProfileId = Form.useWatch('providerProfileId', watchOptions) as string | undefined;
  const selectedIsCustomProviderProfile = (selectedProviderProfileId || CUSTOM_PROVIDER_PROFILE_ID) === CUSTOM_PROVIDER_PROFILE_ID;
  // The switch only applies to a direct native Responses connection; the
  // gateway path flattens the private tool types itself, and the local
  // provider always keeps the full template.
  const isLocalProvider = provider?.id === CODEX_LOCAL_PROVIDER_ID;
  const showCodexResponsesToolSwitch =
    !isLocalProvider && codexResponsesToolProfileApplies(isOfficialMode, selectedApiFormat);
  // A protocol selector only means something when the gateway can take this
  // CLI over; otherwise the upstream format is fixed by the channel and the
  // dropdown is a no-op. `undefined` while the support list loads.
  const { isGatewaySupported } = useGatewaySupportedCliKeys();
  const gatewaySupportsThisCli = isGatewaySupported('codex') !== false;

  // Only a custom `openai_chat` upstream has a use for the reasoning-effort
  // passthrough switch (issue #412); other targets either pass it natively or
  // map it into their own thinking budget.
  const showReasoningPassthrough = codexReasoningPassthroughApplies({
    isOfficial: isOfficialMode,
    isCustomProvider: selectedIsCustomProviderProfile,
    apiFormat: selectedApiFormat,
  });

  // Model discovery passthrough only exists on the native Responses path; a
  // format the gateway must convert cannot hand Codex the upstream catalog.
  const modelDiscoveryNeedsGatewayProxy = !isOfficialMode
    && codexApiFormatNeedsGatewayProxy(selectedApiFormat, { meta: provider?.meta });

  const providerEndpointOptions = React.useMemo(() => {
    if (isOfficialMode && !canSelectProviderCategory) {
      return [{
        value: OFFICIAL_PROVIDER_ENDPOINT_KEY,
        label: t('codex.provider.providerProfileOfficial'),
      }];
    }

    return [
      {
        value: CUSTOM_PROVIDER_ENDPOINT_KEY,
        label: t('codex.provider.providerProfileCustom'),
      },
      ...(canSelectProviderCategory ? [{
        value: OFFICIAL_PROVIDER_ENDPOINT_KEY,
        label: t('codex.provider.providerProfileOfficial'),
      }] : []),
      ...getGatewayProviderProfilesForTool('codex').flatMap((profile) => {
        const endpoints = profile.tools.codex?.endpoints || [];
        return endpoints.map((endpoint) => ({
          value: toGatewayProviderEndpointKey(profile.id, endpoint.id),
          label: `${profile.label} / ${endpoint.label}`,
        }));
      }),
    ];
  }, [canSelectProviderCategory, gatewayProviderProfilesVersion, isOfficialMode, t]);

  // Load OpenCode providers list when import tab is active or in edit mode
  React.useEffect(() => {
    if (mode === 'import' || isEdit) {
      loadOpenCodeProviders();
    }
  }, [mode, isEdit]);

  // 设置 currentBaseUrl
  React.useEffect(() => {
    if (isEdit && selectedIsCustomProviderProfile && codexBaseUrl) {
      setCurrentBaseUrl(codexBaseUrl);
    }
  }, [isEdit, selectedIsCustomProviderProfile, codexBaseUrl]);

  const formInitializedRef = React.useRef(false);
  React.useEffect(() => {
    if (!open) {

    }

    resetFromSettingsConfig(provider?.settingsConfig);
    if (provider) {
      handleProviderCategoryChange(lockedProviderCategory);
    }
    setBillingConfig(getBillingConfigFromMeta(provider?.meta));
    setCustomHeaders(getCustomHeadersFromMeta(provider?.meta));
    setModelRewrites(getModelRewritesFromMeta(provider?.meta));
    setModelServiceTiers(getServiceTierOverridesFromMeta(provider?.meta));
    setSkipPrivacy(getSkipPrivacyFromMeta(provider?.meta));

    if (provider) {
      let settingsConfig: CodexSettingsConfig = {};
      try {
        settingsConfig = JSON.parse(provider.settingsConfig || '{}') as CodexSettingsConfig;
      } catch {
        settingsConfig = {};
      }
      const baseUrl = extractCodexBaseUrl(settingsConfig.config) || '';
      const providerEndpointSelection = lockedProviderCategory === 'official'
        ? {
            providerProfileId: CUSTOM_PROVIDER_PROFILE_ID,
            providerEndpointId: undefined,
          }
        : inferGatewayProviderEndpointSelection({
            tool: 'codex',
            meta: provider.meta,
            providerType: provider.meta?.providerType,
            apiFormat: provider.meta?.apiFormat,
          });
      const providerEndpoint = providerEndpointSelection.providerProfileId === CUSTOM_PROVIDER_PROFILE_ID
        ? undefined
        : findGatewayProviderEndpoint(
            providerEndpointSelection.providerProfileId,
            'codex',
            providerEndpointSelection.providerEndpointId,
          );
      form.setFieldsValue({
        category: provider.category,
        name: provider.name,
        providerEndpointKey: lockedProviderCategory === 'official'
          ? OFFICIAL_PROVIDER_ENDPOINT_KEY
          : toGatewayProviderEndpointKey(
              providerEndpointSelection.providerProfileId,
              providerEndpointSelection.providerEndpointId,
            ),
        providerProfileId: providerEndpointSelection.providerProfileId,
        providerEndpointId: providerEndpointSelection.providerEndpointId,
        baseUrl: baseUrl || providerEndpoint?.baseUrl || '',
        model: extractCodexModel(settingsConfig.config) || providerEndpoint?.model || '',
        apiFormat: providerEndpoint
          ? normalizeCodexApiFormat(providerEndpoint.apiFormat)
          : normalizeCodexApiFormat(provider.meta?.apiFormat),
        notes: provider.notes || '',
        requiresOpenaiAuthMode:
          normalizeCodexRequiresOpenaiAuthMode(settingsConfig.requiresOpenaiAuthMode) ?? 'auto',
        modelDiscoveryEnabled: lockedProviderCategory === 'official'
          ? false
          : readCodexModelDiscoveryEnabled(settingsConfig),
        preserveReasoningEffort: readCodexPreserveReasoningEffort(provider.meta),
        codexResponsesToolSafe:
          resolveCodexResponsesToolProfile(provider.meta, providerEndpoint) === 'safe',
      });
      setCurrentBaseUrl(baseUrl || providerEndpoint?.baseUrl || '');
    } else {
      form.resetFields();
      form.setFieldsValue({
        category: 'custom',
        name: undefined,
        providerEndpointKey: CUSTOM_PROVIDER_ENDPOINT_KEY,
        providerProfileId: CUSTOM_PROVIDER_PROFILE_ID,
        providerEndpointId: undefined,
        apiKey: '',
        baseUrl: '',
        model: '',
        apiFormat: DEFAULT_CODEX_API_FORMAT,
        configToml: '',
        notes: '',
        requiresOpenaiAuthMode: 'auto',
        modelDiscoveryEnabled: false,
        preserveReasoningEffort: true,
        codexResponsesToolSafe: false,
        sourceProvider: undefined,
      });
    }

    setSelectedProvider(null);
    setAvailableModels([]);
    setFetchedModels([]);
    setProcessedBaseUrl('');
    if (!provider) {
      setCurrentBaseUrl('');
    }
    formInitializedRef.current = true;
  }, [form, handleProviderCategoryChange, lockedProviderCategory, open, provider, resetFromSettingsConfig]);

  React.useEffect(() => {
    if (!open || !formInitializedRef.current) {
      return;
    }

    const currentEndpoint = findGatewayProviderEndpoint(
      form.getFieldValue('providerProfileId'),
      'codex',
      form.getFieldValue('providerEndpointId'),
    );
    const currentEndpointModel = currentEndpoint?.model;
    const nextFieldValues = provider
      ? {
          name: provider.name,
          apiKey: codexApiKey,
          baseUrl: codexBaseUrl || currentEndpoint?.baseUrl || '',
          model: codexModel || currentEndpointModel || '',
          apiFormat: currentEndpoint
            ? normalizeCodexApiFormat(currentEndpoint.apiFormat)
            : normalizeCodexApiFormat(provider.meta?.apiFormat),
          configToml: codexConfig,
          notes: provider.notes || '',
        }
      : {
          apiKey: codexApiKey,
          baseUrl: codexBaseUrl,
          model: codexModel,
          apiFormat: form.getFieldValue('apiFormat') || DEFAULT_CODEX_API_FORMAT,
          configToml: codexConfig,
        };

    form.setFieldsValue(nextFieldValues);
  }, [
    codexApiKey,
    codexBaseUrl,
    codexConfig,
    codexModel,
    form,
    gatewayProviderProfilesVersion,
    open,
    provider,
  ]);

  // The profile catalog can arrive from the remote refresh while this form is
  // open. Until the user touches the switch, follow the refreshed preset
  // default; otherwise a stale "full" shown at open time would be saved as an
  // explicit override and pin the provider against the preset's new default.
  React.useEffect(() => {
    if (!open || !formInitializedRef.current) {
      return;
    }
    if (form.isFieldTouched('codexResponsesToolSafe')) {
      return;
    }
    const endpoint = findGatewayProviderEndpoint(
      form.getFieldValue('providerProfileId'),
      'codex',
      form.getFieldValue('providerEndpointId'),
    );
    form.setFieldsValue({
      codexResponsesToolSafe:
        resolveCodexResponsesToolProfile(provider?.meta, endpoint) === 'safe',
    });
  }, [form, gatewayProviderProfilesVersion, open, provider]);

  // 同步 Hook 的 codexConfig 到 Form 的 configToml 字段
  // 当用户在 baseUrl 或 model 输入框输入时，需要实时更新 TOML 编辑器
  const prevCodexConfigRef = React.useRef(codexConfig);
  React.useEffect(() => {
    // 只在表单已初始化且 codexConfig 变化时同步
    if (!formInitializedRef.current) return;
    if (prevCodexConfigRef.current === codexConfig) return;
    
    prevCodexConfigRef.current = codexConfig;
    
    // 获取当前表单的 configToml 值
    const currentFormConfig = form.getFieldValue('configToml') || '';
    
    // 只有当 Hook 的值与 Form 的值不同时才更新，避免不必要的更新
    if (currentFormConfig !== codexConfig) {
      form.setFieldsValue({ configToml: codexConfig });
    }
  }, [codexConfig, form]);

  const loadOpenCodeProviders = async () => {
    setLoadingProviders(true);
    try {
      const providers = await readCurrentOpenCodeProviders();

      // 直接读取 OpenCode 当前配置，避免把“我使用过的供应商”历史库当作当前导入源。
      const openaiProviders: OpenCodeProviderDisplay[] = Object.entries(providers)
        .filter(([, providerConfig]) => providerConfig.npm === '@ai-sdk/openai')
        .map(([providerId, providerConfig]) => {
          const models = Object.entries(providerConfig.models || {}).map(([modelId, model]) => ({
            id: modelId,
            name: model.name || modelId,
          }));

          return {
            id: providerId,
            name: providerConfig.name || providerId,
            baseUrl: providerConfig.options?.baseURL,
            apiKey: providerConfig.options?.apiKey,
            models,
          };
        });

      setOpenCodeProviders(openaiProviders);
    } catch (error) {
      console.error('Failed to load OpenCode providers:', error);
      const errorMsg = error instanceof Error ? error.message : String(error);
      message.error(errorMsg || t('common.error'));
    } finally {
      setLoadingProviders(false);
    }
  };

  const handleProviderSelect = (providerId: string) => {
    const providerData = openCodeProviders.find((p) => p.id === providerId);
    if (!providerData) return;

    setSelectedProvider(providerData);
    setAvailableModels(providerData.models);

    // Process baseUrl: only remove trailing /
    let processedUrl = providerData.baseUrl || '';
    if (processedUrl.endsWith('/')) {
      processedUrl = processedUrl.slice(0, -1);
    }
    setProcessedBaseUrl(processedUrl);
    setCurrentBaseUrl(processedUrl);

    // Update Hook state
    handleApiKeyChange(providerData.apiKey || '');
    handleBaseUrlChange(processedUrl);

    // Auto-fill form
    form.setFieldsValue({
      name: providerData.name,
      providerEndpointKey: CUSTOM_PROVIDER_ENDPOINT_KEY,
      providerProfileId: CUSTOM_PROVIDER_PROFILE_ID,
      providerEndpointId: undefined,
      baseUrl: processedUrl,
      apiKey: providerData.apiKey || '',
      apiFormat: 'openai_chat',
    });
  };

  const handleProviderEndpointChange = (selectionKey: string) => {
    if (selectionKey === OFFICIAL_PROVIDER_ENDPOINT_KEY) {
      if (!canSelectProviderCategory) {
        return;
      }
      handleProviderCategoryChange('official');
      setFetchedModels([]);
      setCurrentBaseUrl('');
      setSkipPrivacy(false);
      form.setFieldsValue({
        category: 'official',
        apiKey: undefined,
        baseUrl: undefined,
        providerEndpointKey: OFFICIAL_PROVIDER_ENDPOINT_KEY,
        providerProfileId: CUSTOM_PROVIDER_PROFILE_ID,
        providerEndpointId: undefined,
        apiFormat: DEFAULT_CODEX_API_FORMAT,
        requiresOpenaiAuthMode: 'auto',
        modelDiscoveryEnabled: false,
        codexResponsesToolSafe: false,
      });
      return;
    }

    const { providerProfileId, providerEndpointId } = parseGatewayProviderEndpointKey(selectionKey);
    if (canSelectProviderCategory && activeProviderCategory !== 'custom') {
      handleProviderCategoryChange('custom');
      form.setFieldsValue({ category: 'custom' });
    }

    if (providerProfileId === CUSTOM_PROVIDER_PROFILE_ID) {
      form.setFieldsValue({
        providerEndpointKey: CUSTOM_PROVIDER_ENDPOINT_KEY,
        providerProfileId,
        providerEndpointId: undefined,
        apiFormat: form.getFieldValue('apiFormat') || DEFAULT_CODEX_API_FORMAT,
        codexResponsesToolSafe: false,
      });
      return;
    }

    const endpoint = findGatewayProviderEndpoint(providerProfileId, 'codex', providerEndpointId);
    if (!endpoint) {
      return;
    }

    const catalogModels = getCodexEndpointCatalogModels(providerProfileId, endpoint);
    const nextModel = endpoint.model || form.getFieldValue('model');

    form.setFieldsValue({
      providerEndpointKey: toGatewayProviderEndpointKey(providerProfileId, endpoint.id),
      providerProfileId,
      providerEndpointId: endpoint.id,
      apiFormat: normalizeCodexApiFormat(endpoint.apiFormat),
      baseUrl: endpoint.baseUrl,
      model: nextModel,
      codexResponsesToolSafe: defaultCodexResponsesToolProfile(endpoint) === 'safe',
    });
    handleBaseUrlChange(endpoint.baseUrl);
    setCurrentBaseUrl(endpoint.baseUrl);

    if (nextModel) {
      handleModelChange(nextModel);
    }

    // Built-in channel presets still seed the initial catalog; editing now
    // happens on the provider card.
    setCodexCatalogModels(catalogModels);
    const nextAutoReview = reconcileCodexAutoReviewModelOverride({
      currentOverride: codexAutoReviewModelOverride,
      nextModels: catalogModels,
      defaultModel: nextModel,
    });
    if (nextAutoReview === null) {
      setCodexAutoReviewModelOverride('');
    }
  };

  const shouldConfirmOpenAiBaseUrlV1 = (
    baseUrl: string | undefined,
    apiFormat: CodexApiFormat | undefined,
    hasSelectedGatewayEndpoint: boolean,
  ): boolean => {
    // 内置 gateway profile endpoint 的 baseUrl 由 profile 提供且已验证可用，
    // 不套用"自定义渠道需以 /v1 结尾"的通用校验。
    if (hasSelectedGatewayEndpoint) {
      return false;
    }
    if (!baseUrl?.trim()) {
      return false;
    }
    const format = normalizeCodexApiFormat(apiFormat);
    if (format !== 'openai_chat' && format !== 'openai_responses') {
      return false;
    }

    // Full-URL providers (AxonHub-style ## suffix) must not be rewritten or warned as base paths.
    let normalizedBaseUrl = baseUrl.trim();
    if (normalizedBaseUrl.endsWith('/')) {
      normalizedBaseUrl = normalizedBaseUrl.slice(0, -1);
    }
    if (normalizedBaseUrl.endsWith('##')) {
      return false;
    }
    return !normalizedBaseUrl.endsWith('/v1');
  };

  const submitProviderForm = async (submittedValues: CodexProviderFormValues & {
    apiKey?: string;
    baseUrl?: string;
    model?: string;
    configToml?: string;
  }) => {
    const selectedCategory = mode === 'import'
      ? 'custom'
      : (activeProviderCategory === 'official' ? 'official' : 'custom');

    if (selectedCategory === 'custom') {
      // Same source as the mode selector's "Follow main model (x)" label and
      // `buildCodexSettingsConfig`: the submitted model field wins, and only a
      // stale/absent form snapshot falls back to the TOML text.
      const resolvedDefaultModel = (
        submittedValues.model || extractCodexModel(submittedValues.configToml) || ''
      ).trim();
      for (const route of Object.values(codexAuxiliaryModels)) {
        if (!route) {
          continue;
        }
        if (route.mode === 'main' && !resolvedDefaultModel) {
          message.error(t('codex.provider.auxiliaryMainModelRequired'));
          return;
        }
        if (route.mode === 'model' && !route.model.trim()) {
          message.error(t('codex.provider.auxiliaryModelRequired'));
          return;
        }
      }
    }

    setLoading(true);
    try {
      const modelDiscoveryEnabledValue = selectedCategory === 'official'
        ? false
        : normalizeCodexModelDiscoveryEnabled(submittedValues.modelDiscoveryEnabled);
      const settingsConfig = getFinalSettingsConfig({
        category: selectedCategory,
        apiKey: submittedValues.apiKey || '',
        baseUrl: submittedValues.baseUrl || '',
        model: submittedValues.model || '',
        config: submittedValues.configToml || '',
        catalogModels: codexCatalogModels,
        autoReviewModelOverride: codexAutoReviewModelOverride,
        requiresOpenaiAuthMode: submittedValues.requiresOpenaiAuthMode,
        modelDiscoveryEnabled: modelDiscoveryEnabledValue,
      });
      const selectedEndpoint = selectedCategory === 'official' || submittedValues.providerProfileId === CUSTOM_PROVIDER_PROFILE_ID
        ? undefined
        : findGatewayProviderEndpoint(
            submittedValues.providerProfileId,
            'codex',
            submittedValues.providerEndpointId,
          );
      const selectedApiFormat = selectedCategory === 'official'
        ? undefined
        : selectedEndpoint
          ? normalizeCodexApiFormat(selectedEndpoint.apiFormat)
          : normalizeCodexApiFormat(submittedValues.apiFormat);
      const gatewayProfile = selectedEndpoint
        ? toGatewayProviderProfileReference('codex', submittedValues.providerProfileId || '', selectedEndpoint.id)
        : undefined;
      const codexResponsesToolProfile =
        !isLocalProvider &&
        codexResponsesToolProfileApplies(selectedCategory === 'official', selectedApiFormat)
          ? codexResponsesToolProfileOverride(
              submittedValues.codexResponsesToolSafe,
              selectedEndpoint,
            )
          : undefined;
      const formValues: CodexProviderFormValues = {
        name: submittedValues.name,
        category: selectedCategory,
        providerEndpointKey: selectedEndpoint
          ? toGatewayProviderEndpointKey(submittedValues.providerProfileId || '', selectedEndpoint.id)
          : CUSTOM_PROVIDER_ENDPOINT_KEY,
        providerProfileId: selectedEndpoint
          ? submittedValues.providerProfileId
          : CUSTOM_PROVIDER_PROFILE_ID,
        providerEndpointId: selectedEndpoint?.id,
        // Endpoint defaults initialize the form; saving always uses its current
        // model and mappings, including user edits, imports and cleared rows.
        settingsConfig,
        modelDiscoveryEnabled: modelDiscoveryEnabledValue,
        apiFormat: selectedApiFormat,
        meta: mergeSkipPrivacyIntoMeta(
          withCodexResponsesToolProfile(
            mergeServiceTierOverridesIntoMeta(
              withCodexPreserveReasoningEffort(
                mergeModelRewritesIntoMeta(
                  mergeCustomHeadersIntoMeta(
                    mergeBillingConfigIntoMeta(
                      mergeGatewayMetaIntoProviderMeta(
                        provider?.meta,
                        gatewayProfile,
                        gatewayProfile ? undefined : selectedApiFormat,
                      ),
                      selectedCategory === 'official'
                        ? { enabled: false, pricingModelSource: 'inherit' }
                        : billingConfig,
                    ),
                    selectedCategory === 'official'
                      ? { enabled: false, headers: [] }
                      : customHeaders,
                  ),
                  selectedCategory === 'official'
                    ? { enabled: false, rewrites: [] }
                    : modelRewrites,
                ),
                submittedValues.preserveReasoningEffort !== false,
                codexReasoningPassthroughApplies({
                  isOfficial: selectedCategory === 'official',
                  isCustomProvider: selectedCategory !== 'official' && !selectedEndpoint,
                  apiFormat: selectedApiFormat,
                }),
              ),
              selectedCategory === 'official'
                ? { enabled: false, overrides: [] }
                : modelServiceTiers,
            ),
            codexResponsesToolProfile,
          ),
          selectedCategory !== 'official' && skipPrivacy,
        ),
        notes: submittedValues.notes,
        sourceProviderId: mode === 'import' ? selectedProvider?.id : undefined,
      };

      await onSubmit(formValues);
      form.resetFields();
      setSelectedProvider(null);
      setAvailableModels([]);
      onCancel();
    } finally {
      setLoading(false);
    }
  };

  const handleSubmit = async () => {
    try {
      const fieldsToValidate = mode === 'import'
        ? ['sourceProvider', 'name', 'apiKey', 'apiFormat', 'configToml', 'notes']
        : [...(canSelectProviderCategory ? ['category'] : []), 'name', ...(!isOfficialMode ? ['providerEndpointKey', 'apiKey', 'baseUrl', 'apiFormat'] : []), 'configToml', 'notes'];

      const values = await form.validateFields(fieldsToValidate);
      const submittedValues = {
        ...(form.getFieldsValue(true) as CodexProviderFormValues),
        ...values,
      };

      const selectedCategory = mode === 'import'
        ? 'custom'
        : (activeProviderCategory === 'official' ? 'official' : 'custom');
      const selectedEndpoint = selectedCategory === 'official' || submittedValues.providerProfileId === CUSTOM_PROVIDER_PROFILE_ID
        ? undefined
        : findGatewayProviderEndpoint(
            submittedValues.providerProfileId,
            'codex',
            submittedValues.providerEndpointId,
          );
      const effectiveApiFormat = selectedCategory === 'official'
        ? undefined
        : selectedEndpoint
          ? normalizeCodexApiFormat(selectedEndpoint.apiFormat)
          : normalizeCodexApiFormat(submittedValues.apiFormat);

      if (shouldConfirmOpenAiBaseUrlV1(submittedValues.baseUrl, effectiveApiFormat, !!selectedEndpoint)) {
        Modal.confirm({
          title: t('common.confirm'),
          content: t('codex.provider.baseUrlConfirmV1'),
          okText: t('common.confirm'),
          cancelText: t('common.cancel'),
          onOk: () => submitProviderForm(submittedValues),
        });
        return;
      }

      await submitProviderForm(submittedValues);
    } catch (error) {
      console.error('Form validation failed:', error);
    }
  };

  const modelSelectOptions = availableModels.map((model) => ({
    label: `${model.name} (${model.id})`,
    value: model.id,
  }));

  const handleFetchModels = async () => {
    const sequence = ++modelFetchSequence.current;
    const isCurrent = () => sequence === modelFetchSequence.current;
    setModelFetchStatus('idle');
    setModelPickerSearch('');
    if (isOfficialMode) {
      setLoadingModels(true);
      try {
        const response = await fetchCodexOfficialModels();
        if (!isCurrent()) return;
        const models = response.models.length > 0 ? response.models : CODEX_OFFICIAL_FALLBACK_MODELS;
        setFetchedModels(models);

        if (response.source === 'bundled') {
          message.info(t('codex.fetchModels.officialBundled', { count: models.length }));
        } else {
          message.success(t('codex.fetchModels.officialUpdated', { count: models.length }));
        }
      } catch (error) {
        if (!isCurrent()) return;
        console.error('Failed to fetch Codex official models:', error);
        setFetchedModels(CODEX_OFFICIAL_FALLBACK_MODELS);
        message.info(t('codex.fetchModels.officialBundled', { count: CODEX_OFFICIAL_FALLBACK_MODELS.length }));
      } finally {
        if (isCurrent()) setLoadingModels(false);
      }
      return;
    }

    const baseUrl = (form.getFieldValue('baseUrl') as string | undefined)?.trim();
    const apiKey = (form.getFieldValue('apiKey') as string | undefined)?.trim();

    if (!baseUrl) {
      message.warning(t('codex.fetchModels.baseUrlRequired'));
      return;
    }

    setLoadingModels(true);
    try {
      const response = await invoke<FetchModelsResponse>('fetch_provider_models', {
        request: {
          baseUrl,
          apiKey: apiKey || undefined,
          apiType: getDefaultModelsApiType(modelsSdkType),
          sdkType: modelsSdkType,
          headers: getEffectiveCustomHeaders(customHeaders),
        },
      });

      if (!isCurrent()) return;
      setFetchedModels(response.models);
      setModelFetchStatus(response.models.length > 0 ? 'idle' : 'empty');
      if (response.models.length > 0) {
        message.success(t('codex.fetchModels.success', { count: response.models.length }));
      } else {
        message.info(t('codex.fetchModels.noModels'));
      }
    } catch (error) {
      if (!isCurrent()) return;
      setModelFetchStatus('error');
      console.error('Failed to fetch Codex models:', error);
      message.error(t('codex.fetchModels.failed'));
    } finally {
      if (isCurrent()) setLoadingModels(false);
    }
  };

  // 根据 baseUrl 辅助匹配 OpenCode 导入候选的模型列表
  // OpenCode 的 URL 可能包含 /v1，所以用包含匹配
  const matchedProviderModels = React.useMemo(() => {
    if (!currentBaseUrl || openCodeProviders.length === 0) {
      return [];
    }

    // 标准化 URL：去掉末尾的 /
    const normalizeUrl = (url: string) => {
      return url.replace(/\/$/, '').toLowerCase();
    };

    const normalizedCurrentUrl = normalizeUrl(currentBaseUrl);

    // 查找匹配的供应商
    const matchedProvider = openCodeProviders.find((p) => {
      if (!p.baseUrl) return false;
      const normalizedProviderUrl = normalizeUrl(p.baseUrl);
      // OpenCode 的 URL 包含 Codex 的 URL，或者反过来
      return normalizedProviderUrl.includes(normalizedCurrentUrl) ||
             normalizedCurrentUrl.includes(normalizedProviderUrl);
    });

    return matchedProvider?.models || [];
  }, [currentBaseUrl, openCodeProviders]);

  // 计算 AutoComplete 选项
  // 优先保留 OpenCode 当前配置里的友好显示名，再补充主动拉取到的额外模型。
  const modelOptions = React.useMemo(() => {
    const options: { label: string; value: string }[] = [];
    const seenIds = new Set<string>();

    matchedProviderModels.forEach((model) => {
      if (!seenIds.has(model.id)) {
        seenIds.add(model.id);
        options.push({
          label: model.name && model.name !== model.id ? `${model.name} (${model.id})` : model.id,
          value: model.id,
        });
      }
    });

    fetchedModels.forEach((model) => {
      if (!seenIds.has(model.id)) {
        seenIds.add(model.id);
        const displayName = model.name || model.id;
        options.push({
          label: displayName && displayName !== model.id ? `${displayName} (${model.id})` : model.id,
          value: model.id,
        });
      }
    });

    // Saved catalog rows are valid default-model values too, so a provider whose
    // catalog was edited on the card keeps suggesting its own model ids.
    codexCatalogModels.forEach((catalogModel) => {
      const modelId = catalogModel.model.trim();
      if (!modelId || seenIds.has(modelId)) {
        return;
      }
      seenIds.add(modelId);
      const displayName = catalogModel.displayName?.trim();
      options.push({
        label: displayName && displayName !== modelId ? `${displayName} (${modelId})` : modelId,
        value: modelId,
      });
    });

    return options;
  }, [codexCatalogModels, fetchedModels, matchedProviderModels]);

  const renderManualTab = () => (
    <Form
      form={form}
      layout="horizontal"
      labelCol={labelCol}
      wrapperCol={wrapperCol}
      onValuesChange={(changedValues) => {
        // 当表单值变化时，同步到 Hook 状态
        if ('apiKey' in changedValues) {
          handleApiKeyChange(changedValues.apiKey || '');
        }
        if ('baseUrl' in changedValues) {
          handleBaseUrlChange(changedValues.baseUrl || '');
          setCurrentBaseUrl(changedValues.baseUrl || '');
        }
        if ('model' in changedValues) {
          handleModelChange(changedValues.model || '');
        }
        if ('configToml' in changedValues) {
          handleConfigChange(changedValues.configToml || '');
        }
        if ('modelDiscoveryEnabled' in changedValues) {
          setCodexModelDiscoveryEnabled(Boolean(changedValues.modelDiscoveryEnabled));
        }
      }}
    >
      <Form.Item
        label={t('codex.provider.providerProfile')}
        required
        extra={
          <>
            <Text type="secondary" style={{ fontSize: 12 }}>
              {t('codex.provider.providerProfileHelp')}
            </Text>
            {/* Non-official providers only: official mode hides the protocol
                selector entirely, so its stale value must not raise a warning. */}
            {!isOfficialMode && codexApiFormatNeedsGatewayProxy(selectedApiFormat, {
              meta: provider?.meta,
            }) ? (
              <div>
                <Text type="warning" style={{ fontSize: 12 }}>
                  {t('codex.provider.apiFormatNeedsGatewayHint', {
                    cli: t('settings.gateway.cli.codex'),
                  })}
                </Text>
              </div>
            ) : null}
          </>
        }
      >
        <div className={isOfficialMode ? undefined : styles.providerProfileRow}>
          <Form.Item
            name="providerEndpointKey"
            noStyle
            initialValue={CUSTOM_PROVIDER_ENDPOINT_KEY}
            rules={[{ required: true, message: t('common.error') }]}
          >
            <Select
              options={providerEndpointOptions}
              disabled={isOfficialMode && !canSelectProviderCategory}
              onChange={handleProviderEndpointChange}
            />
          </Form.Item>
          {!isOfficialMode && (
            <Form.Item
              name="apiFormat"
              noStyle
              initialValue={DEFAULT_CODEX_API_FORMAT}
            >
              <Select
                options={apiFormatOptions}
                disabled={!gatewaySupportsThisCli || !selectedIsCustomProviderProfile}
              />
            </Form.Item>
          )}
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
        label={t('codex.provider.formName')}
        rules={[{ required: true, message: t('common.error') }]}
      >
        <Input placeholder={t('codex.provider.namePlaceholder')} />
      </Form.Item>

      {!isOfficialMode && (
        <>
          <Form.Item
            name="apiKey"
            label={t('codex.provider.apiKey')}
            rules={[{ required: true, message: t('common.error') }]}
          >
            {/* Guarded for the same reason as base url below: the hook trims
                this value and an effect writes it back on every keystroke. */}
            <ImeSafeInput
              type={showApiKey ? 'text' : 'password'}
              placeholder={t('codex.provider.apiKeyPlaceholder')}
              addonAfter={
                <Button
                  type="text"
                  size="small"
                  icon={showApiKey ? <EyeInvisibleOutlined /> : <EyeOutlined />}
                  onClick={() => setShowApiKey(!showApiKey)}
                >
                  {showApiKey ? t('common.provider.hideApiKey') : t('common.provider.showApiKey')}
                </Button>
              }
            />
          </Form.Item>

          <Form.Item
            name="requiresOpenaiAuthMode"
            label={t('codex.provider.requiresOpenaiAuth')}
            extra={
              <Text
                type={preserveOfficialAuthOnSwitch ? 'warning' : 'secondary'}
                style={{ fontSize: 12 }}
              >
                {preserveOfficialAuthOnSwitch
                  ? t('codex.provider.requiresOpenaiAuthPreserveHint')
                  : t('codex.provider.requiresOpenaiAuthHelp')}
              </Text>
            }
          >
            <Select
              options={REQUIRES_OPENAI_AUTH_MODE_OPTIONS.map(({ value, labelKey }) => ({
                value,
                label: t(labelKey),
              }))}
            />
          </Form.Item>

          <Form.Item
            name="baseUrl"
            label={t('codex.provider.baseUrl')}
            rules={[{ required: true, message: t('common.error') }]}
            extra={<Text type="secondary" style={{ fontSize: 12 }}>{t('codex.provider.baseUrlHelp')}</Text>}
          >
            {/* Guarded: `onValuesChange` sanitizes this field into hook state and
                an effect writes it straight back, which would otherwise rewrite
                the value mid-composition on macOS (issue #409). */}
            <ImeSafeInput placeholder="https://your-api-endpoint.com/v1" />
          </Form.Item>

          {showCodexResponsesToolSwitch && (
            <Form.Item
              name="codexResponsesToolSafe"
              label={t('codex.provider.responsesToolSafe')}
              valuePropName="checked"
              extra={
                <Text type="secondary" style={{ fontSize: 12 }}>
                  {t('codex.provider.responsesToolSafeHelp')}
                </Text>
              }
            >
              <Switch />
            </Form.Item>
          )}

          <Form.Item
            name="modelDiscoveryEnabled"
            label={t('codex.provider.modelDiscovery')}
            valuePropName="checked"
            extra={
              <Text type="secondary" style={{ fontSize: 12 }}>
                {t('codex.provider.modelDiscoveryHelp')}
              </Text>
            }
          >
            <Switch />
          </Form.Item>

          {modelDiscoveryEnabled && (
            <Form.Item wrapperCol={{ offset: labelCol.span, span: wrapperCol.span }}>
              <InlineNotice
                type={modelDiscoveryNeedsGatewayProxy ? 'warning' : 'info'}
                title={modelDiscoveryNeedsGatewayProxy
                  ? t('codex.provider.modelDiscoveryGatewayWarning')
                  : t('codex.provider.modelDiscoveryNoticeTitle')}
                description={modelDiscoveryNeedsGatewayProxy
                  ? undefined
                  : t('codex.provider.modelDiscoveryNoticeDescription')}
              />
            </Form.Item>
          )}
        </>
      )}

      <Form.Item
        label={t('codex.provider.modelName')}
        extra={<Text type="secondary" style={{ fontSize: 12 }}>{t('codex.provider.modelNameHelp')}</Text>}
      >
        <div className={styles.modelFieldRow}>
          <div className={styles.modelInput}>
            <Form.Item name="model" noStyle>
              <ImeSafeAutoComplete
                options={modelOptions}
                placeholder={t('codex.provider.modelNamePlaceholder')}
                style={{ width: '100%' }}
                filterOption={filterModelOption}
              />
            </Form.Item>
          </div>
          {isOfficialMode && (
            <Button
              icon={<CloudDownloadOutlined />}
              loading={loadingModels}
              onClick={handleFetchModels}
            >
              {t('codex.fetchModels.button')}
            </Button>
          )}
          {fetchedModels.length > 0 && (
            <Select
              className={styles.modelPicker}
              aria-label={t('codex.fetchModels.choose')}
              placeholder={t('codex.fetchModels.browse', { count: fetchedModels.length })}
              // Keep browsing independent of the manually entered model. In
              // particular, an unknown current id must not filter out all results.
              value={undefined}
              showSearch
              searchValue={modelPickerSearch}
              onSearch={setModelPickerSearch}
              onOpenChange={() => setModelPickerSearch('')}
              optionFilterProp="label"
              options={fetchedModels.map((model) => ({
                value: model.id,
                label: model.name && model.name !== model.id
                  ? `${model.name} (${model.id})`
                  : model.id,
                title: model.name && model.name !== model.id
                  ? `${model.name} (${model.id})`
                  : model.id,
              }))}
              onChange={(modelId: string) => {
                form.setFieldValue('model', modelId);
                handleModelChange(modelId);
                setModelPickerSearch('');
              }}
              disabled={loadingModels}
              notFoundContent={t('codex.fetchModels.noMatches')}
            />
          )}
        </div>
        {modelFetchStatus !== 'idle' && (
          <Text role="status" type={modelFetchStatus === 'error' ? 'danger' : 'secondary'}>
            {modelFetchStatus === 'error' ? t('codex.fetchModels.failed') : t('codex.fetchModels.noModels')}
          </Text>
        )}
        {!isOfficialMode && (
          <Text type="secondary" style={{ display: 'block', marginTop: 6, fontSize: 12 }}>
            {t('codex.provider.modelMappingMovedHint')}
          </Text>
        )}
      </Form.Item>

      {showReasoningPassthrough && (
        <Form.Item
          name="preserveReasoningEffort"
          label={t('codex.provider.reasoningPassthrough')}
          valuePropName="checked"
          initialValue
          extra={
            <Text type="secondary" style={{ fontSize: 12 }}>
              {t('codex.provider.reasoningPassthroughHelp')}
            </Text>
          }
        >
          <Switch />
        </Form.Item>
      )}

      <Form.Item
        name="configToml"
        label="config.toml"
        extra={<Text type="secondary" style={{ fontSize: 12 }}>{t('codex.provider.configTomlHelp')}</Text>}
        rules={[validateTomlRule(t('codex.provider.configTomlInvalid'))]}
      >
        <TomlEditorFormItem
          placeholder={t('codex.provider.configTomlPlaceholder')}
        />
      </Form.Item>

      {renderAuxiliaryModels()}

      <ProviderFormSections
        editable={!isOfficialMode}
        showBilling={gatewaySupportsThisCli}
        billing={billingConfig}
        onBillingChange={setBillingConfig}
        showBillingServiceTiers={gatewaySupportsThisCli}
        showCustomHeaders={gatewaySupportsThisCli}
        customHeaders={customHeaders}
        onCustomHeadersChange={setCustomHeaders}
        showModelRewrites={gatewaySupportsThisCli}
        modelRewrites={modelRewrites}
        onModelRewritesChange={setModelRewrites}
        showModelServiceTiers={gatewaySupportsThisCli}
        modelServiceTiers={modelServiceTiers}
        onModelServiceTiersChange={setModelServiceTiers}
        showSkipPrivacy={gatewaySupportsThisCli}
        skipPrivacy={skipPrivacy}
        onSkipPrivacyChange={setSkipPrivacy}
        notesRows={2}
        notesResetKey={notesCollapseResetKey}
      />
    </Form>
  );

  const renderImportTab = () => (
    <div>
      <Form
        form={form}
        layout="horizontal"
        labelCol={labelCol}
        wrapperCol={wrapperCol}
        onValuesChange={(changedValues) => {
          // 当表单值变化时，同步到 Hook 状态
          if ('apiKey' in changedValues) {
            handleApiKeyChange(changedValues.apiKey || '');
          }
          if ('baseUrl' in changedValues) {
            handleBaseUrlChange(changedValues.baseUrl || '');
          }
          if ('model' in changedValues) {
            handleModelChange(changedValues.model || '');
          }
          if ('configToml' in changedValues) {
            handleConfigChange(changedValues.configToml || '');
          }
        }}
      >
        <Form.Item
          name="sourceProvider"
          label={t('codex.import.selectProvider')}
          rules={[{ required: true, message: t('common.error') }]}
        >
          <Select
            placeholder={t('codex.import.selectProviderPlaceholder')}
            loading={loadingProviders}
            onChange={handleProviderSelect}
            options={openCodeProviders.map((p) => ({
              label: `${p.name} (${p.baseUrl || ''})`,
              value: p.id,
            }))}
          />
        </Form.Item>

        {selectedProvider && (
          <InlineNotice
            title={t('codex.import.importInfo')}
            description={
              <Space direction="vertical" size={4}>
                <div>{t('codex.import.providerName')}: {selectedProvider.name}</div>
                <div>{t('codex.import.baseUrl')}: {processedBaseUrl}</div>
                <div>{t('codex.import.availableModels')}: {availableModels.length > 0 ? t('codex.import.modelsCount', { count: availableModels.length }) : '-'}</div>
              </Space>
            }
            type="success"
            style={{ marginBottom: 16 }}
          />
        )}

        <Form.Item name="name" label={t('codex.provider.formName')}>
          <Input placeholder={t('codex.provider.namePlaceholder')} disabled />
        </Form.Item>

        <Form.Item name="apiKey" label={t('codex.provider.apiKey')}>
          <Input type="password" disabled />
        </Form.Item>

        <Form.Item name="apiFormat" label={t('codex.provider.apiFormat')} initialValue="openai_chat">
          <Select options={apiFormatOptions} disabled />
        </Form.Item>

        {availableModels.length > 0 && (
          <>
            <InlineNotice
              title={t('codex.model.selectFromProvider')}
              type="info"
              style={{ marginBottom: 16 }}
            />

            <Form.Item name="model" label={t('codex.import.selectDefaultModel')}>
              <Select
                placeholder={t('codex.model.defaultModelPlaceholder')}
                options={modelSelectOptions}
                allowClear
                showSearch
              />
            </Form.Item>
          </>
        )}

        <Form.Item
          name="configToml"
          label="config.toml"
          extra={<Text type="secondary" style={{ fontSize: 12 }}>{t('codex.provider.configTomlHelp')}</Text>}
          rules={[validateTomlRule(t('codex.provider.configTomlInvalid'))]}
        >
          <TomlEditorFormItem
            placeholder={t('codex.provider.configTomlPlaceholder')}
          />
        </Form.Item>

        <ProviderFormSections
          editable={!isOfficialMode}
          showBilling={false}
          billing={billingConfig}
          onBillingChange={setBillingConfig}
          customHeaders={customHeaders}
          onCustomHeadersChange={setCustomHeaders}
          modelRewrites={modelRewrites}
          onModelRewritesChange={setModelRewrites}
          modelServiceTiers={modelServiceTiers}
          onModelServiceTiersChange={setModelServiceTiers}
          notesRows={2}
          notesResetKey={notesCollapseResetKey}
        />
      </Form>
    </div>
  );

  const renderAuxiliaryModels = () => {
    if (isOfficialMode) {
      return null;
    }

    const unsupportedShape = memoriesModels.unsupportedShape;
    const memoriesDisabled = !!unsupportedShape;

    return (
      <Form.Item wrapperCol={sectionWrapperCol}>
        <ProviderConfigCollapse
          title={t('codex.provider.auxiliarySectionTitle')}
          expanded={auxiliaryExpanded}
          onExpandedChange={setAuxiliaryExpanded}
          icon={<Sparkles />}
        >
          <div className={styles.auxiliaryBody}>
            <p className={styles.auxiliaryDescription}>
              {t('codex.provider.auxiliarySectionHelp')}
            </p>
            {AUXILIARY_TASK_ROWS.map(({ task, labelKey }) => {
              const route = codexAuxiliaryModels[task];
              const mode: AuxiliaryModeSelection = route?.mode ?? 'auto';
              return (
                <div key={task} className={styles.auxiliaryTaskRow}>
                  <span className={styles.auxiliaryTaskLabel}>{t(labelKey)}</span>
                  <Select<AuxiliaryModeSelection>
                    className={styles.auxiliaryModeSelect}
                    value={mode}
                    options={[
                      {
                        value: 'auto',
                        label: t('codex.provider.auxiliaryModeAuto'),
                      },
                      {
                        value: 'main',
                        label: defaultModel
                          ? t('codex.provider.auxiliaryModeMainWithModel', {
                              model: defaultModel,
                            })
                          : t('codex.provider.auxiliaryModeMainNoDefault'),
                        disabled: !defaultModel,
                      },
                      {
                        value: 'model',
                        label: t('codex.provider.auxiliaryModeModel'),
                      },
                    ]}
                    onChange={(nextMode) => handleAuxiliaryModeChange(task, nextMode)}
                  />
                  {mode === 'model' && (
                    <ImeSafeAutoComplete
                      className={styles.auxiliaryModelInput}
                      options={modelOptions}
                      value={route?.mode === 'model' ? route.model : ''}
                      placeholder={t('codex.provider.auxiliaryModelPlaceholder')}
                      filterOption={filterModelOption}
                      style={{ width: '100%' }}
                      onChange={(value) => handleAuxiliaryModelChange(task, value ?? '')}
                    />
                  )}
                </div>
              );
            })}
            <p className={styles.auxiliaryDescription}>
              {t('codex.provider.auxiliaryBehaviorHelp')}
            </p>

            <div className={styles.auxiliaryDivider} />

            <p className={styles.auxiliarySubtitle}>
              {t('codex.provider.nativeMemoriesTitle')}
            </p>
            <p className={styles.auxiliaryDescription}>
              {t('codex.provider.nativeMemoriesHelp')}
            </p>
            {unsupportedShape && (
              <InlineNotice
                type="warning"
                title={t(MEMORIES_UNSUPPORTED_MESSAGE_KEYS[unsupportedShape])}
              />
            )}
            <div className={styles.nativeMemoriesRow}>
              <span className={styles.nativeMemoriesLabel}>
                {t('codex.provider.nativeMemoriesExtractModel')}
              </span>
              <ImeSafeAutoComplete
                className={styles.nativeMemoriesInput}
                options={modelOptions}
                value={memoriesDraft.extractModel}
                disabled={memoriesDisabled}
                placeholder={t('codex.provider.nativeMemoriesDefaultPlaceholder')}
                filterOption={filterModelOption}
                style={{ width: '100%' }}
                onChange={(value) => handleMemoriesModelChange('extractModel', value ?? '')}
              />
            </div>
            <div className={styles.nativeMemoriesRow}>
              <span className={styles.nativeMemoriesLabel}>
                {t('codex.provider.nativeMemoriesConsolidationModel')}
              </span>
              <ImeSafeAutoComplete
                className={styles.nativeMemoriesInput}
                options={modelOptions}
                value={memoriesDraft.consolidationModel}
                disabled={memoriesDisabled}
                placeholder={t('codex.provider.nativeMemoriesDefaultPlaceholder')}
                filterOption={filterModelOption}
                style={{ width: '100%' }}
                onChange={(value) => handleMemoriesModelChange('consolidationModel', value ?? '')}
              />
            </div>
          </div>
        </ProviderConfigCollapse>
      </Form.Item>
    );
  };

  return (
    <Modal
      title={
        isEdit
          ? t('codex.provider.editProvider')
          : mode === 'import'
            ? t('codex.import.title')
            : t('codex.provider.addProvider')
      }
      open={open}
      onCancel={() => {
        modelFetchSequence.current += 1;
        onCancel();
      }}
      onOk={handleSubmit}
      confirmLoading={loading}
      width={STANDARD_FORM_MODAL_WIDTH}
      okText={t('common.save')}
      cancelText={t('common.cancel')}
    >
      {isEdit || mode === 'manual' ? renderManualTab() : renderImportTab()}
    </Modal>
  );
};

export default CodexProviderFormModal;
