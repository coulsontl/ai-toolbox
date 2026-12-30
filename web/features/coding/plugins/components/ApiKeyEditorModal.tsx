import React from 'react';
import {
  App,
  AppButton,
  AppIconButton,
  Dropdown,
  Input,
  Modal,
  Radio,
  Select,
  Tooltip,
  type InputRef,
  type MenuProps,
} from '@/ui';
import {
  Ban,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Copy,
  Eye,
  EyeOff,
  Gauge,
  Layers,
  Plus,
  RefreshCw,
  Save,
  Search,
  Server,
  Shield,
  Wrench,
  X,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import { SegmentedTabs } from '@/components/common/SegmentedTabs';
import {
  createPluginApiKey,
  revealPluginApiKey,
  updatePluginApiKey,
  type PluginApiKeyAccessScope,
  type PluginApiKeyView,
  type RateLimitWindowMode,
} from '@/services';
import { copyTextToClipboard } from '@/services/clipboardApi';
import {
  BUILTIN_SEARCH_MCP_TOOLS,
  applyApiKeyPermissionPreset,
  detectApiKeyPermissionPreset,
  formatAllowedIpsInput,
  formatUsdCost,
  generateRandomApiKeySecret,
  parseAllowedIpsInput,
  resolveEffectiveChannelScope,
  resolveEffectiveToolScope,
  validateCustomApiKeyInput,
  type ApiKeyPermissionPreset,
  type ApiKeyToolOption,
  type CustomApiKeyValidationError,
} from '../utils/apiKeyHelpers';
import {
  apiKeyViewToLimitsDraft,
  createEmptyApiKeyLimitsDraft,
  draftToApiKeyCreateLimits,
  draftToApiKeyUpdateLimits,
  formatApiKeyLimitValidationError,
  formatApiKeyLimitsSummaryChips,
  validateApiKeyLimitsDraft,
  type ApiKeyLimitNumericField,
  type ApiKeyLimitValidationIssue,
  type ApiKeyLimitsDraft,
} from '../utils/apiKeyLimitHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import modalStyles from './PluginModals.module.less';
import styles from './ApiKeyModals.module.less';

/** One selectable allowed-channel entry in the editor. */
export interface ApiKeyChannelOption {
  id: string;
  name: string;
  source: 'plugin' | 'custom';
  enabled: boolean;
  tags?: string[];
  /** Owning plugin spec for `source: 'plugin'` options; used to drop stale entries. */
  pluginSpec?: string;
}

export interface ApiKeyEditorSavedResult {
  item: PluginApiKeyView;
  /** Present after creation; the parent opens the reveal modal with it. */
  secretKey?: string;
}

interface ApiKeyEditorModalProps {
  open: boolean;
  /** `null` creates a new key; otherwise edits that record. */
  apiKey: PluginApiKeyView | null;
  channels: ApiKeyChannelOption[];
  /** Built-in search tools plus the plugin MCP tools currently exposed. */
  toolOptions: ApiKeyToolOption[];
  onClose: () => void;
  onSaved: (result: ApiKeyEditorSavedResult) => void;
}

const SCOPE_OPTIONS: PluginApiKeyAccessScope[] = ['all', 'selected', 'none'];

const ScopeSegmented: React.FC<{
  value: PluginApiKeyAccessScope;
  ariaLabel: string;
  onChange: (value: PluginApiKeyAccessScope) => void;
}> = ({ value, ariaLabel, onChange }) => {
  const { t } = useTranslation();

  const labelFor = (scope: PluginApiKeyAccessScope): string => {
    if (scope === 'all') {
      return t('plugins.apiKeys.editor.scopeAll');
    }
    if (scope === 'selected') {
      return t('plugins.apiKeys.editor.scopeSelected');
    }
    return t('plugins.apiKeys.editor.scopeNone');
  };

  return (
    <SegmentedTabs<PluginApiKeyAccessScope>
      value={value}
      ariaLabel={ariaLabel}
      options={SCOPE_OPTIONS.map((scope) => ({ value: scope, label: labelFor(scope) }))}
      onChange={onChange}
    />
  );
};

const ScopeStateBox: React.FC<{
  tone: 'ok' | 'off';
  icon: React.ReactNode;
  text: string;
}> = ({ tone, icon, text }) => (
  <div className={styles.scopeStateBox}>
    <span
      className={`${styles.scopeStateIcon} ${
        tone === 'ok' ? styles.scopeStateIconOk : styles.scopeStateIconOff
      }`}
      aria-hidden="true"
    >
      {icon}
    </span>
    <span className={styles.scopeStateText}>{text}</span>
  </div>
);

interface SelectOption {
  value: string;
  label: string;
}

type ApiKeyRateLimitDimensionKey = 'rpm' | 'rph' | 'rpd' | 'tpm' | 'concurrency';

const RATE_LIMIT_DIMENSION_ORDER: readonly ApiKeyRateLimitDimensionKey[] = [
  'rpm',
  'rph',
  'rpd',
  'tpm',
  'concurrency',
];

const RATE_LIMIT_DIMENSION_FIELDS: Record<
  ApiKeyRateLimitDimensionKey,
  readonly ApiKeyLimitNumericField[]
> = {
  rpm: ['rpm'],
  rph: ['rph'],
  rpd: ['rpd'],
  tpm: ['tpm'],
  concurrency: ['maxConcurrent', 'queueSize', 'queueTimeoutMs'],
};

const RATE_LIMIT_PRIMARY_FIELD: Record<ApiKeyRateLimitDimensionKey, ApiKeyLimitNumericField> = {
  rpm: 'rpm',
  rph: 'rph',
  rpd: 'rpd',
  tpm: 'tpm',
  concurrency: 'maxConcurrent',
};

function rateLimitDimensionHasValue(
  draft: ApiKeyLimitsDraft,
  key: ApiKeyRateLimitDimensionKey,
): boolean {
  return RATE_LIMIT_DIMENSION_FIELDS[key].some((field) => draft[field].trim() !== '');
}

function initialVisibleRateLimitDimensions(
  draft: ApiKeyLimitsDraft,
): Set<ApiKeyRateLimitDimensionKey> {
  return new Set(
    RATE_LIMIT_DIMENSION_ORDER.filter((key) => rateLimitDimensionHasValue(draft, key)),
  );
}

interface ApiKeyRateLimitEditorProps {
  value: ApiKeyLimitsDraft;
  onChange: (next: ApiKeyLimitsDraft) => void;
  suppressQueueHint?: boolean;
}

/**
 * Rate limit rows embedded in the API key editor. Mirrors the channel rate
 * limit dimension editor (window mode + on-demand dimensions) without scope
 * selection or per-model rules.
 */
const ApiKeyRateLimitEditor: React.FC<ApiKeyRateLimitEditorProps> = ({
  value,
  onChange,
  suppressQueueHint = false,
}) => {
  const { t } = useTranslation();
  const [visibleKeys, setVisibleKeys] = React.useState<Set<ApiKeyRateLimitDimensionKey>>(
    () => initialVisibleRateLimitDimensions(value),
  );
  const inputRefs = React.useRef<
    Partial<Record<ApiKeyRateLimitDimensionKey, InputRef | null>>
  >({});
  const pendingFocusRef = React.useRef<ApiKeyRateLimitDimensionKey | null>(null);

  React.useEffect(() => {
    const pendingKey = pendingFocusRef.current;
    if (!pendingKey || !visibleKeys.has(pendingKey)) {
      return;
    }
    pendingFocusRef.current = null;
    inputRefs.current[pendingKey]?.focus();
  }, [visibleKeys]);

  const updateField = (field: ApiKeyLimitNumericField, raw: string) => {
    const next: ApiKeyLimitsDraft = { ...value };
    next[field] = raw;
    onChange(next);
  };

  const addDimension = (key: ApiKeyRateLimitDimensionKey) => {
    pendingFocusRef.current = key;
    setVisibleKeys((current) => {
      if (current.has(key)) {
        return current;
      }
      const next = new Set(current);
      next.add(key);
      return next;
    });
  };

  const removeDimension = (key: ApiKeyRateLimitDimensionKey) => {
    const next: ApiKeyLimitsDraft = { ...value };
    RATE_LIMIT_DIMENSION_FIELDS[key].forEach((field) => {
      next[field] = '';
    });
    onChange(next);
    setVisibleKeys((current) => {
      if (!current.has(key)) {
        return current;
      }
      const nextKeys = new Set(current);
      nextKeys.delete(key);
      return nextKeys;
    });
  };

  const dimensionMeta: Record<ApiKeyRateLimitDimensionKey, {
    title: string;
    description: string;
    unit: string;
  }> = {
    rpm: {
      title: t('plugins.accounts.rateLimit.dimensionItems.rpm.title'),
      description: t('plugins.accounts.rateLimit.dimensionItems.rpm.description'),
      unit: t('plugins.accounts.rateLimit.dimensionItems.rpm.unit'),
    },
    rph: {
      title: t('plugins.accounts.rateLimit.dimensionItems.rph.title'),
      description: t('plugins.accounts.rateLimit.dimensionItems.rph.description'),
      unit: t('plugins.accounts.rateLimit.dimensionItems.rph.unit'),
    },
    rpd: {
      title: t('plugins.accounts.rateLimit.dimensionItems.rpd.title'),
      description: t('plugins.accounts.rateLimit.dimensionItems.rpd.description'),
      unit: t('plugins.accounts.rateLimit.dimensionItems.rpd.unit'),
    },
    tpm: {
      title: t('plugins.accounts.rateLimit.dimensionItems.tpm.title'),
      description: t('plugins.accounts.rateLimit.dimensionItems.tpm.description'),
      unit: t('plugins.accounts.rateLimit.dimensionItems.tpm.unit'),
    },
    concurrency: {
      title: t('plugins.accounts.rateLimit.dimensionItems.concurrency.title'),
      description: t('plugins.accounts.rateLimit.dimensionItems.concurrency.description'),
      unit: t('plugins.accounts.rateLimit.dimensionItems.concurrency.unit'),
    },
  };

  const visibleItems = RATE_LIMIT_DIMENSION_ORDER.filter((key) => visibleKeys.has(key));
  const availableItems = RATE_LIMIT_DIMENSION_ORDER.filter((key) => !visibleKeys.has(key));
  const addMenuItems: MenuProps['items'] = availableItems.map((key) => ({
    key,
    label: (
      <span className={styles.limitsAddMenuLabel}>
        <span className={styles.limitsAddMenuTitle}>{dimensionMeta[key].title}</span>
        <span className={styles.limitsAddMenuHint}>{dimensionMeta[key].description}</span>
      </span>
    ),
  }));

  const addLimitButton = availableItems.length > 0 ? (
    <Dropdown
      trigger={['click']}
      menu={{
        items: addMenuItems,
        onClick: ({ key }) => addDimension(key as ApiKeyRateLimitDimensionKey),
      }}
    >
      <AppButton
        size="sm"
        variant="subtle"
        icon={<Plus size={13} aria-hidden="true" />}
        aria-haspopup="menu"
      >
        {t('plugins.accounts.rateLimit.addLimit')}
      </AppButton>
    </Dropdown>
  ) : null;

  const windowModeHint = value.windowMode === 'sliding'
    ? t('plugins.accounts.rateLimit.windowSlidingHint')
    : t('plugins.accounts.rateLimit.windowFixedHint');

  const maxConcurrentValue = Number(value.maxConcurrent.trim() || '0');
  const queueSizeValue = Number(value.queueSize.trim() || '0');
  const showQueueHint = !suppressQueueHint
    && Number.isFinite(maxConcurrentValue)
    && maxConcurrentValue > 0
    && (!Number.isFinite(queueSizeValue) || queueSizeValue <= 0);

  return (
    <>
      <div className={`${styles.formRow} ${styles.limitsFormRow}`}>
        <span className={styles.formRowLabel}>
          {t('plugins.accounts.rateLimit.windowModeLabel')}
        </span>
        <div className={styles.limitsRowControl}>
          <Radio.Group
            className={styles.limitsRadioGroup}
            value={value.windowMode}
            onChange={(event) => {
              onChange({
                ...value,
                windowMode: event.target.value as RateLimitWindowMode,
              });
            }}
          >
            <Radio value="fixed">{t('plugins.accounts.rateLimit.windowFixed')}</Radio>
            <Radio value="sliding">{t('plugins.accounts.rateLimit.windowSliding')}</Radio>
          </Radio.Group>
          <span className={styles.limitsFieldHint}>{windowModeHint}</span>
        </div>
      </div>
      <div className={`${styles.formRow} ${styles.limitsFormRow}`}>
        <span className={styles.formRowLabel}>
          {t('plugins.accounts.rateLimit.rulesLabel')}
        </span>
        <div className={styles.limitsRowControl}>
          {visibleItems.length === 0 ? (
            <div className={styles.limitsEmptyRuleRow}>
              {addLimitButton}
              <span className={styles.limitsFieldHint}>
                {t('plugins.accounts.rateLimit.emptyHint')}
              </span>
            </div>
          ) : (
            <>
              <div className={styles.limitsDimensionList}>
                {visibleItems.map((key) => {
                  const meta = dimensionMeta[key];
                  const primaryField = RATE_LIMIT_PRIMARY_FIELD[key];
                  return (
                    <div key={key} className={styles.limitsDimensionCard}>
                      <div className={styles.limitsDimensionRow}>
                        <div className={styles.limitsDimensionInfo}>
                          <span className={styles.limitsDimensionTitle}>{meta.title}</span>
                          <span className={styles.limitsDimensionDescription}>
                            {meta.description}
                          </span>
                        </div>
                        <div className={styles.limitsDimensionControl}>
                          <Input
                            ref={(node) => {
                              inputRefs.current[key] = node;
                            }}
                            className={styles.limitsValueInput}
                            value={value[primaryField]}
                            onChange={(event) => updateField(primaryField, event.target.value)}
                            placeholder={t('plugins.accounts.rateLimit.placeholder')}
                            inputMode="numeric"
                            autoComplete="off"
                            aria-label={meta.title}
                          />
                          <span className={styles.limitsUnit}>{meta.unit}</span>
                          <AppIconButton
                            size="sm"
                            icon={<X size={13} aria-hidden="true" />}
                            title={t('plugins.accounts.rateLimit.removeLimit', {
                              name: meta.title,
                            })}
                            onClick={() => removeDimension(key)}
                          />
                        </div>
                      </div>
                      {key === 'concurrency' ? (
                        <>
                          <div className={styles.limitsConcurrencyOptions}>
                            <div className={styles.limitsSubFieldRow}>
                              <div className={styles.limitsDimensionInfo}>
                                <span className={styles.limitsSubFieldLabel}>
                                  {t('plugins.accounts.rateLimit.fields.queueSize')}
                                </span>
                                <span className={styles.limitsDimensionDescription}>
                                  {t('plugins.accounts.rateLimit.queueSizeHint')}
                                </span>
                              </div>
                              <div className={styles.limitsDimensionControl}>
                                <Input
                                  className={styles.limitsValueInput}
                                  value={value.queueSize}
                                  onChange={(event) => (
                                    updateField('queueSize', event.target.value)
                                  )}
                                  placeholder={t('plugins.accounts.rateLimit.placeholder')}
                                  inputMode="numeric"
                                  autoComplete="off"
                                  aria-label={t('plugins.accounts.rateLimit.fields.queueSize')}
                                />
                                <span className={styles.limitsUnit} aria-hidden="true" />
                                <span className={styles.limitsRemoveSlot} aria-hidden="true" />
                              </div>
                            </div>
                            <div className={styles.limitsSubFieldRow}>
                              <div className={styles.limitsDimensionInfo}>
                                <span className={styles.limitsSubFieldLabel}>
                                  {t('plugins.accounts.rateLimit.fields.queueTimeoutMs')}
                                </span>
                                <span className={styles.limitsDimensionDescription}>
                                  {t('plugins.accounts.rateLimit.queueTimeoutHint')}
                                </span>
                              </div>
                              <div className={styles.limitsDimensionControl}>
                                <Input
                                  className={styles.limitsValueInput}
                                  value={value.queueTimeoutMs}
                                  onChange={(event) => (
                                    updateField('queueTimeoutMs', event.target.value)
                                  )}
                                  placeholder={t('plugins.accounts.rateLimit.placeholder')}
                                  inputMode="numeric"
                                  autoComplete="off"
                                  aria-label={
                                    t('plugins.accounts.rateLimit.fields.queueTimeoutMs')
                                  }
                                />
                                <span className={styles.limitsUnit} aria-hidden="true" />
                                <span className={styles.limitsRemoveSlot} aria-hidden="true" />
                              </div>
                            </div>
                          </div>
                          {showQueueHint ? (
                            <InlineNotice
                              type="info"
                              title={t('plugins.accounts.rateLimit.queueUnboundedHint')}
                            />
                          ) : null}
                        </>
                      ) : null}
                    </div>
                  );
                })}
              </div>
              {addLimitButton ? (
                <div className={styles.limitsAddRow}>{addLimitButton}</div>
              ) : null}
            </>
          )}
        </div>
      </div>
    </>
  );
};

const ApiKeyEditorModal: React.FC<ApiKeyEditorModalProps> = ({
  open,
  apiKey,
  channels,
  toolOptions,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();

  const [name, setName] = React.useState('');
  const [remark, setRemark] = React.useState('');
  const [secretInput, setSecretInput] = React.useState('');
  const [originalSecret, setOriginalSecret] = React.useState<string | null>(null);
  const [secretVisible, setSecretVisible] = React.useState(false);
  const [secretLoading, setSecretLoading] = React.useState(false);
  const [secretLoadError, setSecretLoadError] = React.useState<string | null>(null);
  const [channelScope, setChannelScope] = React.useState<PluginApiKeyAccessScope>('all');
  const [selectedChannels, setSelectedChannels] = React.useState<string[]>([]);
  const [toolScope, setToolScope] = React.useState<PluginApiKeyAccessScope>('all');
  const [selectedTools, setSelectedTools] = React.useState<string[]>([]);
  const [allowedIpsText, setAllowedIpsText] = React.useState('');
  const [ipExpanded, setIpExpanded] = React.useState(false);
  const [limitsDraft, setLimitsDraft] = React.useState<ApiKeyLimitsDraft>(
    () => createEmptyApiKeyLimitsDraft(),
  );
  const [limitsExpanded, setLimitsExpanded] = React.useState(false);
  const [limitsError, setLimitsError] = React.useState<ApiKeyLimitValidationIssue | null>(null);
  const [saving, setSaving] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);
  const secretRequestSeqRef = React.useRef(0);

  const loadOriginalSecret = React.useCallback(async (keyId: string) => {
    secretRequestSeqRef.current += 1;
    const requestSeq = secretRequestSeqRef.current;
    setSecretLoading(true);
    setSecretLoadError(null);
    try {
      const secret = await revealPluginApiKey(keyId);
      if (secretRequestSeqRef.current !== requestSeq) {
        return;
      }
      const normalizedSecret = secret.trim();
      setOriginalSecret(normalizedSecret);
      setSecretInput(normalizedSecret);
    } catch (error) {
      if (secretRequestSeqRef.current !== requestSeq) {
        return;
      }
      setOriginalSecret(null);
      setSecretLoadError(formatPluginError(error));
    } finally {
      if (secretRequestSeqRef.current === requestSeq) {
        setSecretLoading(false);
      }
    }
  }, []);

  React.useEffect(() => {
    secretRequestSeqRef.current += 1;
    if (!open) {
      return;
    }
    setName(apiKey?.name ?? '');
    setRemark(apiKey?.remark ?? '');
    setSecretInput('');
    setOriginalSecret(null);
    setSecretVisible(!apiKey);
    setSecretLoading(false);
    setSecretLoadError(null);
    const initialChannelScope = apiKey ? resolveEffectiveChannelScope(apiKey) : 'all';
    const initialToolScope = apiKey ? resolveEffectiveToolScope(apiKey) : 'all';
    setChannelScope(initialChannelScope);
    setSelectedChannels(
      initialChannelScope === 'selected' ? (apiKey?.allowedChannelIds ?? []) : [],
    );
    setToolScope(initialToolScope);
    setSelectedTools(
      initialToolScope === 'selected' ? (apiKey?.allowedToolNames ?? []) : [],
    );
    setAllowedIpsText(formatAllowedIpsInput(apiKey?.allowedIps ?? []));
    setIpExpanded(false);
    setLimitsDraft(
      apiKey ? apiKeyViewToLimitsDraft(apiKey) : createEmptyApiKeyLimitsDraft(),
    );
    setLimitsExpanded(false);
    setLimitsError(null);
    setSaving(false);
    setFormError(null);
    if (apiKey) {
      void loadOriginalSecret(apiKey.id);
    }
  }, [apiKey, loadOriginalSecret, open]);

  const channelById = React.useMemo(
    () => new Map(channels.map((channel) => [channel.id, channel])),
    [channels],
  );

  const toolOptionByName = React.useMemo(
    () => new Map(toolOptions.map((option) => [option.mcpName, option])),
    [toolOptions],
  );

  const builtinToolOptions = React.useMemo<ApiKeyToolOption[]>(() => {
    const byName = new Map(
      toolOptions
        .filter((option) => option.source === 'builtin-search')
        .map((option) => [option.mcpName, option]),
    );
    return BUILTIN_SEARCH_MCP_TOOLS.map((mcpName) => byName.get(mcpName) ?? {
      mcpName,
      label: mcpName,
      description: '',
      source: 'builtin-search' as const,
      available: true,
    });
  }, [toolOptions]);

  const pluginToolOptions = React.useMemo<ApiKeyToolOption[]>(() => {
    const builtinNames = new Set<string>(BUILTIN_SEARCH_MCP_TOOLS);
    const seen = new Set<string>();
    const options: ApiKeyToolOption[] = [];
    for (const option of toolOptions) {
      if (option.source !== 'plugin') {
        continue;
      }
      const mcpName = option.mcpName.trim();
      if (!mcpName || builtinNames.has(mcpName) || seen.has(mcpName)) {
        continue;
      }
      seen.add(mcpName);
      options.push({ ...option, mcpName });
    }
    return options;
  }, [toolOptions]);

  const unavailableToolNames = React.useMemo(() => {
    const known = new Set<string>(BUILTIN_SEARCH_MCP_TOOLS);
    for (const option of pluginToolOptions) {
      if (option.available) {
        known.add(option.mcpName);
      }
    }
    return selectedTools.filter((toolName) => !known.has(toolName));
  }, [pluginToolOptions, selectedTools]);

  const toolSearchTextByName = React.useMemo(() => {
    const searchTextByName = new Map<string, string>();
    for (const option of [...builtinToolOptions, ...pluginToolOptions]) {
      searchTextByName.set(
        option.mcpName,
        [
          option.mcpName,
          option.label,
          option.description,
          option.pluginName ?? '',
        ].join(' ').toLowerCase(),
      );
    }
    for (const toolName of unavailableToolNames) {
      searchTextByName.set(toolName, toolName.toLowerCase());
    }
    return searchTextByName;
  }, [builtinToolOptions, pluginToolOptions, unavailableToolNames]);

  const channelGroups = React.useMemo(() => {
    const knownIds = new Set(channels.map((channel) => channel.id));
    const pluginOptions: SelectOption[] = channels
      .filter((channel) => channel.source === 'plugin')
      .map((channel) => ({
        value: channel.id,
        label: channel.name,
      }));
    const customOptions: SelectOption[] = channels
      .filter((channel) => channel.source === 'custom')
      .map((channel) => ({
        value: channel.id,
        label: channel.enabled
          ? channel.name
          : `${channel.name}${t('plugins.apiKeys.editor.channelDisabledSuffix')}`,
      }));
    // A key can still reference a channel that was deleted after it was
    // created; keep the id selectable so the reader can see and remove it.
    const missingOptions: SelectOption[] = selectedChannels
      .filter((id) => !knownIds.has(id))
      .map((id) => ({
        value: id,
        label: t('plugins.apiKeys.editor.channelUnavailable', { id }),
      }));

    const groups: Array<{ label: string; options: SelectOption[] }> = [];
    if (pluginOptions.length > 0) {
      groups.push({
        label: t('plugins.apiKeys.editor.channelGroupPlugin'),
        options: pluginOptions,
      });
    }
    if (customOptions.length > 0) {
      groups.push({
        label: t('plugins.apiKeys.editor.channelGroupCustom'),
        options: customOptions,
      });
    }
    if (missingOptions.length > 0) {
      groups.push({
        label: t('plugins.apiKeys.editor.channelGroupMissing'),
        options: missingOptions,
      });
    }
    return groups;
  }, [channels, selectedChannels, t]);

  const toolGroups = React.useMemo(() => {
    const groups: Array<{ label: string; options: SelectOption[] }> = [];
    if (builtinToolOptions.length > 0) {
      groups.push({
        label: t('plugins.apiKeys.editor.toolGroupBuiltin'),
        options: builtinToolOptions.map((option) => ({
          value: option.mcpName,
          label: option.mcpName,
        })),
      });
    }
    if (pluginToolOptions.length > 0) {
      groups.push({
        label: t('plugins.apiKeys.editor.toolGroupPlugin'),
        options: pluginToolOptions.map((option) => ({
          value: option.mcpName,
          label: option.mcpName,
        })),
      });
    }
    if (unavailableToolNames.length > 0) {
      groups.push({
        label: t('plugins.apiKeys.editor.toolGroupUnavailable'),
        options: unavailableToolNames.map((toolName) => ({
          value: toolName,
          label: toolName,
        })),
      });
    }
    return groups;
  }, [builtinToolOptions, pluginToolOptions, t, unavailableToolNames]);

  const activePreset = detectApiKeyPermissionPreset(
    channelScope,
    selectedChannels,
    toolScope,
    selectedTools,
  );

  const presetEntries: Array<{
    id: ApiKeyPermissionPreset;
    icon: React.ReactNode;
    title: string;
    description: string;
  }> = [
    {
      id: 'search_only',
      icon: <Search size={13} aria-hidden="true" />,
      title: t('plugins.apiKeys.editor.presets.searchOnly'),
      description: t('plugins.apiKeys.editor.presets.searchOnlyDesc'),
    },
    {
      id: 'full',
      icon: <Layers size={13} aria-hidden="true" />,
      title: t('plugins.apiKeys.editor.presets.full'),
      description: t('plugins.apiKeys.editor.presets.fullDesc'),
    },
    {
      id: 'channels_only',
      icon: <Server size={13} aria-hidden="true" />,
      title: t('plugins.apiKeys.editor.presets.channelsOnly'),
      description: t('plugins.apiKeys.editor.presets.channelsOnlyDesc'),
    },
    {
      id: 'tools_only',
      icon: <Wrench size={13} aria-hidden="true" />,
      title: t('plugins.apiKeys.editor.presets.toolsOnly'),
      description: t('plugins.apiKeys.editor.presets.toolsOnlyDesc'),
    },
  ];

  const searchToolsAllSelected = BUILTIN_SEARCH_MCP_TOOLS.every((toolName) =>
    selectedTools.includes(toolName));

  const handleApplyPreset = (preset: ApiKeyPermissionPreset) => {
    const next = applyApiKeyPermissionPreset(preset);
    setChannelScope(next.channelScope);
    setSelectedChannels(next.allowedChannelIds);
    setToolScope(next.toolScope);
    setSelectedTools(next.allowedToolNames);
    setFormError(null);
  };

  const handleChannelScopeChange = (nextScope: PluginApiKeyAccessScope) => {
    setChannelScope(nextScope);
    if (nextScope !== 'selected') {
      setSelectedChannels([]);
    }
    setFormError(null);
  };

  const handleToolScopeChange = (nextScope: PluginApiKeyAccessScope) => {
    setToolScope(nextScope);
    if (nextScope !== 'selected') {
      setSelectedTools([]);
    }
    setFormError(null);
  };

  const handleSelectSearchTools = () => {
    setSelectedTools((current) => {
      const next = [...current];
      for (const toolName of BUILTIN_SEARCH_MCP_TOOLS) {
        if (!next.includes(toolName)) {
          next.push(toolName);
        }
      }
      return next;
    });
    setFormError(null);
  };

  const summaryChannelValue = React.useMemo(() => {
    if (channelScope === 'all') {
      return t('plugins.apiKeys.editor.summaryAll');
    }
    if (channelScope === 'none') {
      return t('plugins.apiKeys.editor.summaryDisabled');
    }
    if (selectedChannels.length === 0) {
      return t('plugins.apiKeys.editor.summaryUnset');
    }
    const names = selectedChannels.map((id) => channelById.get(id)?.name ?? id);
    if (names.length <= 2) {
      return names.join(', ');
    }
    return `${names.slice(0, 2).join(', ')} +${names.length - 2}`;
  }, [channelById, channelScope, selectedChannels, t]);

  const summaryToolValue = React.useMemo(() => {
    if (toolScope === 'all') {
      return t('plugins.apiKeys.editor.summaryAll');
    }
    if (toolScope === 'none') {
      return t('plugins.apiKeys.editor.summaryDisabled');
    }
    if (selectedTools.length === 0) {
      return t('plugins.apiKeys.editor.summaryUnset');
    }
    if (selectedTools.length <= 3) {
      return selectedTools.join(', ');
    }
    return `${selectedTools.slice(0, 3).join(', ')} +${selectedTools.length - 3}`;
  }, [selectedTools, t, toolScope]);

  const handleRetryLoadSecret = () => {
    if (apiKey) {
      void loadOriginalSecret(apiKey.id);
    }
  };

  const handleToggleSecretVisible = () => {
    setSecretVisible((current) => !current);
  };

  const handleCopySecret = async () => {
    const valueToCopy = secretInput.trim();
    if (!valueToCopy) {
      return;
    }
    try {
      await copyTextToClipboard(valueToCopy);
      message.success(t('plugins.apiKeys.copySuccess'));
    } catch (error) {
      message.error(
        t('plugins.apiKeys.copyFailed', { error: formatPluginError(error) }),
      );
    }
  };

  const handleRegenerateSecret = () => {
    setSecretInput(generateRandomApiKeySecret());
    setSecretVisible(true);
    setFormError(null);
  };

  const customKeyErrorMessage = (errorCode: CustomApiKeyValidationError): string => {
    if (errorCode === 'empty') {
      return t('plugins.apiKeys.editor.apiKeyRequired');
    }
    if (errorCode === 'too_short') {
      return t('plugins.apiKeys.editor.apiKeyTooShort');
    }
    if (errorCode === 'too_long') {
      return t('plugins.apiKeys.editor.apiKeyTooLong');
    }
    return t('plugins.apiKeys.editor.apiKeyInvalidChars');
  };

  const allowedIpEntryCount = parseAllowedIpsInput(allowedIpsText).length;

  const limitsSummaryLabels = React.useMemo(() => ({
    concurrency: t('plugins.apiKeys.limits.chip.concurrency'),
    requests: t('plugins.apiKeys.limits.chip.requests'),
  }), [t]);

  const limitsSummaryChips = React.useMemo(
    () => formatApiKeyLimitsSummaryChips(
      draftToApiKeyCreateLimits(limitsDraft),
      limitsSummaryLabels,
    ),
    [limitsDraft, limitsSummaryLabels],
  );

  const limitsSummaryText = React.useMemo(() => {
    if (limitsSummaryChips.length === 0) {
      return t('plugins.apiKeys.limits.unlimited');
    }
    const visibleChips = limitsSummaryChips.slice(0, 4);
    const overflow = limitsSummaryChips.length - visibleChips.length;
    return `${visibleChips.join(' · ')}${overflow > 0 ? ` +${overflow}` : ''}`;
  }, [limitsSummaryChips, t]);

  const limitsErrorMessage = React.useMemo(
    () => formatApiKeyLimitValidationError(t, limitsError),
    [limitsError, t],
  );

  const handleLimitsChange = (next: ApiKeyLimitsDraft) => {
    setLimitsDraft(next);
    setLimitsError(null);
  };

  const handleSave = async () => {
    const trimmedName = name.trim();
    if (!trimmedName) {
      setFormError(t('plugins.apiKeys.editor.nameRequired'));
      return;
    }
    if (apiKey && secretLoading) {
      return;
    }
    if (channelScope === 'selected' && selectedChannels.length === 0) {
      setFormError(t('plugins.apiKeys.editor.channelsSelectionRequired'));
      return;
    }
    if (toolScope === 'selected' && selectedTools.length === 0) {
      setFormError(t('plugins.apiKeys.editor.toolsSelectionRequired'));
      return;
    }
    const limitsIssue = validateApiKeyLimitsDraft(limitsDraft);
    if (limitsIssue) {
      setFormError(null);
      setLimitsError(limitsIssue);
      setLimitsExpanded(true);
      return;
    }
    const trimmedSecret = secretInput.trim();
    let customKeyToSubmit: string | undefined;
    if (apiKey) {
      // When reveal failed `originalSecret` is null: an empty input keeps the
      // stored key untouched, while any typed value is validated and saved.
      const secretChanged = originalSecret !== null
        ? trimmedSecret !== originalSecret
        : trimmedSecret.length > 0;
      if (secretChanged) {
        const validationError = validateCustomApiKeyInput(trimmedSecret);
        if (validationError) {
          setFormError(customKeyErrorMessage(validationError));
          return;
        }
        customKeyToSubmit = trimmedSecret;
      }
    } else if (trimmedSecret.length > 0) {
      const validationError = validateCustomApiKeyInput(trimmedSecret);
      if (validationError) {
        setFormError(customKeyErrorMessage(validationError));
        return;
      }
      customKeyToSubmit = trimmedSecret;
    }
    setSaving(true);
    setFormError(null);
    try {
      const allowedIps = parseAllowedIpsInput(allowedIpsText);
      const allowedChannelIds = channelScope === 'selected' ? selectedChannels : [];
      const allowedToolNames = toolScope === 'selected' ? selectedTools : [];
      if (apiKey) {
        const item = await updatePluginApiKey({
          id: apiKey.id,
          name: trimmedName,
          remark: remark.trim(),
          channelScope,
          allowedChannelIds,
          toolScope,
          allowedToolNames,
          allowedIps,
          ...draftToApiKeyUpdateLimits(limitsDraft),
          ...(customKeyToSubmit !== undefined ? { key: customKeyToSubmit } : {}),
        });
        onSaved({ item });
      } else {
        const created = await createPluginApiKey({
          name: trimmedName,
          remark: remark.trim(),
          channelScope,
          allowedChannelIds,
          toolScope,
          allowedToolNames,
          allowedIps,
          ...draftToApiKeyCreateLimits(limitsDraft),
          ...(customKeyToSubmit !== undefined ? { key: customKeyToSubmit } : {}),
        });
        onSaved({ item: created.item, secretKey: created.secretKey });
      }
    } catch (error) {
      setFormError(
        t('plugins.apiKeys.editor.saveFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal
      open={open}
      title={apiKey
        ? t('plugins.apiKeys.editor.editTitle')
        : t('plugins.apiKeys.editor.createTitle')}
      width={STANDARD_FORM_MODAL_WIDTH}
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      rootClassName={styles.modalRoot}
    >
      <div className={modalStyles.content}>
        <div
          className={styles.presetBar}
          role="group"
          aria-label={t('plugins.apiKeys.editor.presetsLabel')}
        >
          <span className={styles.presetBarLabel}>
            {t('plugins.apiKeys.editor.presetBarLabel')}
          </span>
          {presetEntries.map((entry) => (
            <Tooltip key={entry.id} title={entry.description}>
              <button
                type="button"
                className={`${styles.presetButton} ${
                  activePreset === entry.id ? styles.presetButtonActive : ''
                }`}
                aria-pressed={activePreset === entry.id}
                onClick={() => handleApplyPreset(entry.id)}
              >
                {entry.icon}
                <span>{entry.title}</span>
              </button>
            </Tooltip>
          ))}
        </div>

        <div className={styles.basicFields}>
          <label className={styles.formRow}>
            <span className={styles.formRowLabel}>
              {t('plugins.apiKeys.editor.name')}
              <span className={styles.requiredMark} aria-hidden="true">*</span>
            </span>
            <Input
              className={styles.textInput}
              value={name}
              maxLength={80}
              placeholder={t('plugins.apiKeys.editor.namePlaceholder')}
              aria-label={t('plugins.apiKeys.editor.name')}
              onChange={(event) => {
                setName(event.target.value);
                setFormError(null);
              }}
            />
          </label>

          <div className={styles.secretSection}>
            <div className={styles.formRow}>
              <span className={styles.formRowLabel}>
                <span>{t('plugins.apiKeys.editor.apiKey')}</span>
                {apiKey ? (
                  <span className={styles.requiredMark} aria-hidden="true">*</span>
                ) : null}
              </span>
              <div className={styles.secretControls}>
                <div className={styles.secretInputWrap}>
                  <Input
                    className={`${styles.textInput} ${styles.secretInput}`}
                    type={secretVisible ? 'text' : 'password'}
                    value={secretInput}
                    disabled={Boolean(apiKey) && secretLoading}
                    autoComplete="off"
                    spellCheck={false}
                    placeholder={
                      apiKey
                        ? (secretLoading
                          ? t('plugins.apiKeys.editor.apiKeyLoading')
                          : t('plugins.apiKeys.editor.apiKeyEditPlaceholder'))
                        : t('plugins.apiKeys.editor.apiKeyCreatePlaceholder')
                    }
                    aria-label={t('plugins.apiKeys.editor.apiKey')}
                    onChange={(event) => {
                      setSecretInput(event.target.value);
                      setFormError(null);
                    }}
                  />
                </div>
                <button
                  type="button"
                  className={styles.secretIconButton}
                  title={secretVisible
                    ? t('plugins.apiKeys.editor.apiKeyHide')
                    : t('plugins.apiKeys.editor.apiKeyShow')}
                  aria-label={secretVisible
                    ? t('plugins.apiKeys.editor.apiKeyHide')
                    : t('plugins.apiKeys.editor.apiKeyShow')}
                  onClick={handleToggleSecretVisible}
                >
                  {secretVisible
                    ? <EyeOff size={14} aria-hidden="true" />
                    : <Eye size={14} aria-hidden="true" />}
                </button>
                <button
                  type="button"
                  className={styles.secretIconButton}
                  disabled={secretLoading || !secretInput.trim()}
                  title={t('plugins.apiKeys.editor.apiKeyCopy')}
                  aria-label={t('plugins.apiKeys.editor.apiKeyCopy')}
                  onClick={() => void handleCopySecret()}
                >
                  <Copy size={14} aria-hidden="true" />
                </button>
                <button
                  type="button"
                  className={styles.secretIconButton}
                  disabled={Boolean(apiKey) && secretLoading}
                  title={t('plugins.apiKeys.editor.apiKeyRegenerate')}
                  aria-label={t('plugins.apiKeys.editor.apiKeyRegenerate')}
                  onClick={handleRegenerateSecret}
                >
                  <RefreshCw size={14} aria-hidden="true" />
                </button>
              </div>
            </div>
            {secretLoadError ? (
              <InlineNotice
                type="error"
                title={t('plugins.apiKeys.editor.apiKeyLoadFailed', {
                  error: secretLoadError,
                })}
                action={(
                  <button
                    type="button"
                    className={modalStyles.textButton}
                    onClick={handleRetryLoadSecret}
                  >
                    {t('common.retry')}
                  </button>
                )}
              />
            ) : null}
          </div>

          <label className={styles.formRow}>
            <span className={styles.formRowLabel}>
              {t('plugins.apiKeys.editor.remark')}
            </span>
            <Input
              className={styles.textInput}
              value={remark}
              maxLength={200}
              placeholder={t('plugins.apiKeys.editor.remarkPlaceholder')}
              aria-label={t('plugins.apiKeys.editor.remark')}
              onChange={(event) => setRemark(event.target.value)}
            />
          </label>
        </div>

        <div className={styles.scopeGrid}>
          <section
            className={styles.scopePanel}
            aria-label={t('plugins.apiKeys.editor.channelPanelTitle')}
          >
            <div className={styles.scopeHeader}>
              <span className={styles.scopeTitle}>
                <Server size={14} aria-hidden="true" />
                <span>{t('plugins.apiKeys.editor.channelPanelTitle')}</span>
              </span>
              <ScopeSegmented
                value={channelScope}
                ariaLabel={t('plugins.apiKeys.editor.channelScopeAria')}
                onChange={handleChannelScopeChange}
              />
            </div>
            <div className={styles.scopeBody}>
              {channelScope === 'all' ? (
                <ScopeStateBox
                  tone="ok"
                  icon={<CheckCircle2 size={14} />}
                  text={t('plugins.apiKeys.editor.channelAllHint')}
                />
              ) : null}
              {channelScope === 'none' ? (
                <ScopeStateBox
                  tone="off"
                  icon={<Ban size={14} />}
                  text={t('plugins.apiKeys.editor.channelNoneHint')}
                />
              ) : null}
              {channelScope === 'selected' ? (
                <div className={styles.formControlStack}>
                  <Select
                    mode="multiple"
                    allowClear
                    className={styles.selectWide}
                    value={selectedChannels}
                    options={channelGroups}
                    aria-label={t('plugins.apiKeys.editor.channels')}
                    showSearch={{
                      filterOption: (inputValue, option) => {
                        const needle = inputValue.trim().toLowerCase();
                        if (!needle) {
                          return true;
                        }
                        const optionRecord = option as {
                          value?: string | number;
                          label?: React.ReactNode;
                        } | undefined;
                        const channel = channelById.get(String(optionRecord?.value ?? ''));
                        const label = typeof optionRecord?.label === 'string'
                          ? optionRecord.label
                          : '';
                        const tags = channel?.tags ?? [];
                        return [label, ...tags].join(' ').toLowerCase().includes(needle);
                      },
                    }}
                    placeholder={t('plugins.apiKeys.editor.channelsPlaceholder')}
                    onChange={(values) => {
                      setSelectedChannels(values);
                      setFormError(null);
                    }}
                  />
                  <span className={modalStyles.sectionHint}>
                    {t('plugins.apiKeys.editor.channelsHint')}
                  </span>
                </div>
              ) : null}
            </div>
          </section>

          <section
            className={styles.scopePanel}
            aria-label={t('plugins.apiKeys.editor.toolPanelTitle')}
          >
            <div className={styles.scopeHeader}>
              <span className={styles.scopeTitle}>
                <Wrench size={14} aria-hidden="true" />
                <span>{t('plugins.apiKeys.editor.toolPanelTitle')}</span>
              </span>
              <ScopeSegmented
                value={toolScope}
                ariaLabel={t('plugins.apiKeys.editor.toolScopeAria')}
                onChange={handleToolScopeChange}
              />
            </div>
            <div className={styles.scopeBody}>
              {toolScope === 'all' ? (
                <ScopeStateBox
                  tone="ok"
                  icon={<CheckCircle2 size={14} />}
                  text={t('plugins.apiKeys.editor.toolAllHint')}
                />
              ) : null}
              {toolScope === 'none' ? (
                <ScopeStateBox
                  tone="off"
                  icon={<Ban size={14} />}
                  text={t('plugins.apiKeys.editor.toolNoneHint')}
                />
              ) : null}
              {toolScope === 'selected' ? (
                <div className={styles.formControlStack}>
                  <Select
                    mode="multiple"
                    allowClear
                    className={styles.selectWide}
                    value={selectedTools}
                    options={toolGroups}
                    aria-label={t('plugins.apiKeys.editor.toolsPlaceholder')}
                    showSearch={{
                      filterOption: (inputValue, option) => {
                        const needle = inputValue.trim().toLowerCase();
                        if (!needle) {
                          return true;
                        }
                        const optionRecord = option as {
                          value?: string | number;
                        } | undefined;
                        const toolName = String(optionRecord?.value ?? '');
                        const haystack = toolSearchTextByName.get(toolName)
                          ?? toolName.toLowerCase();
                        return haystack.includes(needle);
                      },
                    }}
                    optionRender={(option) => {
                      const toolName = String(option.value ?? '');
                      const tool = toolOptionByName.get(toolName);
                      if (!tool || tool.available === false) {
                        return (
                          <div className={styles.toolOption}>
                            <div className={styles.toolOptionHeader}>
                              <span className={styles.toolOptionName}>{toolName}</span>
                              <span
                                className={`${styles.toolOptionTag} ${styles.toolOptionTagMuted}`}
                              >
                                {t('plugins.apiKeys.editor.toolUnavailableTag')}
                              </span>
                            </div>
                          </div>
                        );
                      }
                      const meta = [
                        tool.label && tool.label !== tool.mcpName ? tool.label : '',
                        tool.pluginName ?? '',
                      ].filter(Boolean).join(' · ');
                      return (
                        <div className={styles.toolOption}>
                          <div className={styles.toolOptionHeader}>
                            <span className={styles.toolOptionName}>{tool.mcpName}</span>
                            {tool.source === 'builtin-search' ? (
                              <span className={styles.toolOptionTag}>
                                {t('plugins.apiKeys.editor.toolBuiltinTag')}
                              </span>
                            ) : null}
                            {meta ? (
                              <span className={styles.toolOptionMeta}>{meta}</span>
                            ) : null}
                          </div>
                          {tool.description ? (
                            <span className={styles.toolOptionDesc}>
                              {tool.description}
                            </span>
                          ) : null}
                        </div>
                      );
                    }}
                    placeholder={t('plugins.apiKeys.editor.toolsPlaceholder')}
                    onChange={(values) => {
                      setSelectedTools(values);
                      setFormError(null);
                    }}
                  />
                  <div className={styles.toolQuickRow}>
                    <span className={modalStyles.sectionHint}>
                      {t('plugins.apiKeys.editor.toolsHint')}
                    </span>
                    <button
                      type="button"
                      className={styles.toolQuickAction}
                      disabled={searchToolsAllSelected}
                      onClick={handleSelectSearchTools}
                    >
                      {t('plugins.apiKeys.editor.toolSelectSearch')}
                    </button>
                  </div>
                </div>
              ) : null}
            </div>
          </section>
        </div>

        <div className={styles.ipPanel}>
          <button
            type="button"
            className={styles.ipHeader}
            aria-expanded={ipExpanded}
            onClick={() => setIpExpanded((current) => !current)}
          >
            <span className={styles.ipHeaderTitle}>
              {ipExpanded
                ? <ChevronDown size={14} aria-hidden="true" />
                : <ChevronRight size={14} aria-hidden="true" />}
              <Shield size={13} aria-hidden="true" />
              <span>{t('plugins.apiKeys.editor.allowedIpsTitle')}</span>
            </span>
            <span
              className={`${styles.ipStatusTag} ${
                allowedIpEntryCount > 0 ? styles.ipStatusTagActive : ''
              }`}
            >
              {allowedIpEntryCount > 0
                ? t('plugins.apiKeys.editor.allowedIpsConfigured', {
                  count: allowedIpEntryCount,
                })
                : t('plugins.apiKeys.editor.allowedIpsUnlimited')}
            </span>
          </button>
          {ipExpanded ? (
            <div className={styles.ipBody}>
              <Input.TextArea
                className={styles.textInput}
                value={allowedIpsText}
                autoSize={{ minRows: 2, maxRows: 4 }}
                placeholder={t('plugins.apiKeys.editor.allowedIpsPlaceholder')}
                aria-label={t('plugins.apiKeys.editor.allowedIps')}
                onChange={(event) => setAllowedIpsText(event.target.value)}
              />
              <span className={modalStyles.sectionHint}>
                {t('plugins.apiKeys.editor.allowedIpsHint')}
              </span>
            </div>
          ) : null}
        </div>

        <div className={styles.ipPanel}>
          <button
            type="button"
            className={styles.ipHeader}
            aria-expanded={limitsExpanded}
            onClick={() => setLimitsExpanded((current) => !current)}
          >
            <span className={styles.ipHeaderTitle}>
              {limitsExpanded
                ? <ChevronDown size={14} aria-hidden="true" />
                : <ChevronRight size={14} aria-hidden="true" />}
              <Gauge size={13} aria-hidden="true" />
              <span>{t('plugins.apiKeys.limits.title')}</span>
            </span>
            <span
              className={`${styles.ipStatusTag} ${styles.limitsStatusTag} ${
                limitsSummaryChips.length > 0 ? styles.ipStatusTagActive : ''
              }`}
              title={limitsSummaryChips.length > 0
                ? limitsSummaryChips.join(' · ')
                : undefined}
            >
              {limitsSummaryText}
            </span>
          </button>
          {limitsExpanded ? (
            <div className={styles.limitsBody}>
              {limitsErrorMessage ? (
                <InlineNotice type="error" title={limitsErrorMessage} />
              ) : null}
              <section
                className={styles.limitsSubsection}
                aria-label={t('plugins.apiKeys.limits.quotaTitle')}
              >
                <div className={styles.limitsSubsectionHeader}>
                  <span className={styles.limitsSubsectionTitle}>
                    {t('plugins.apiKeys.limits.quotaTitle')}
                  </span>
                  <span className={styles.limitsSubsectionHint}>
                    {t('plugins.apiKeys.limits.quotaHint')}
                  </span>
                </div>
                <label className={`${styles.formRow} ${styles.limitsFormRow}`}>
                  <span className={styles.formRowLabel}>
                    {t('plugins.apiKeys.limits.maxTotalCostUsd')}
                  </span>
                  <span className={styles.limitsRowControl}>
                    <Input
                      className={styles.limitsInput}
                      prefix="$"
                      value={limitsDraft.maxTotalCostUsd}
                      placeholder={t('plugins.apiKeys.limits.placeholder')}
                      inputMode="decimal"
                      autoComplete="off"
                      aria-label={t('plugins.apiKeys.limits.maxTotalCostUsd')}
                      onChange={(event) => handleLimitsChange({
                        ...limitsDraft,
                        maxTotalCostUsd: event.target.value,
                      })}
                    />
                    {apiKey ? (
                      <span className={styles.limitsCurrentHint}>
                        {t('plugins.apiKeys.limits.currentCost', {
                          value: formatUsdCost(apiKey.usage.totalCostUsd),
                        })}
                      </span>
                    ) : null}
                  </span>
                </label>
                <label className={`${styles.formRow} ${styles.limitsFormRow}`}>
                  <span className={styles.formRowLabel}>
                    {t('plugins.apiKeys.limits.maxTotalRequests')}
                  </span>
                  <span className={styles.limitsRowControl}>
                    <Input
                      className={styles.limitsInput}
                      value={limitsDraft.maxTotalRequests}
                      placeholder={t('plugins.apiKeys.limits.placeholder')}
                      inputMode="numeric"
                      autoComplete="off"
                      aria-label={t('plugins.apiKeys.limits.maxTotalRequests')}
                      onChange={(event) => handleLimitsChange({
                        ...limitsDraft,
                        maxTotalRequests: event.target.value,
                      })}
                    />
                    {apiKey ? (
                      <span className={styles.limitsCurrentHint}>
                        {t('plugins.apiKeys.limits.currentRequests', {
                          value: apiKey.usage.requestCount.toLocaleString(),
                        })}
                      </span>
                    ) : null}
                  </span>
                </label>
              </section>
              <section
                className={styles.limitsSubsection}
                aria-label={t('plugins.apiKeys.limits.rateLimitTitle')}
              >
                <div className={styles.limitsSubsectionHeader}>
                  <span className={styles.limitsSubsectionTitle}>
                    {t('plugins.apiKeys.limits.rateLimitTitle')}
                  </span>
                </div>
                <ApiKeyRateLimitEditor
                  value={limitsDraft}
                  onChange={handleLimitsChange}
                  suppressQueueHint={Boolean(limitsError)}
                />
              </section>
            </div>
          ) : null}
        </div>

        {formError ? <InlineNotice type="error" title={formError} /> : null}

        <div className={styles.editorFooter}>
          <div className={styles.footerSummary} aria-live="polite">
            <span
              className={`${styles.summaryChip} ${
                channelScope === 'none' ? styles.summaryChipOff : styles.summaryChipActive
              }`}
            >
              {t('plugins.apiKeys.editor.summaryChannel', {
                value: summaryChannelValue,
              })}
            </span>
            <span
              className={`${styles.summaryChip} ${
                toolScope === 'none' ? styles.summaryChipOff : styles.summaryChipActive
              }`}
            >
              {t('plugins.apiKeys.editor.summaryTool', { value: summaryToolValue })}
            </span>
          </div>
          <div className={modalStyles.footerActions}>
            <button
              type="button"
              className={modalStyles.actionButton}
              disabled={saving}
              onClick={onClose}
            >
              {t('common.cancel')}
            </button>
            <button
              type="button"
              className={`${modalStyles.actionButton} ${modalStyles.actionButtonPrimary}`}
              disabled={saving || (Boolean(apiKey) && secretLoading)}
              onClick={() => void handleSave()}
            >
              <Save size={15} aria-hidden="true" />
              <span>
                {saving
                  ? t('plugins.apiKeys.editor.saving')
                  : t('plugins.apiKeys.editor.save')}
              </span>
            </button>
          </div>
        </div>
      </div>
    </Modal>
  );
};

export default ApiKeyEditorModal;
