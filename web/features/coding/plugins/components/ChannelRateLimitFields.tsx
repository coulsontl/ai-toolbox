import React from 'react';
import {
  AppButton,
  AppIconButton,
  Dropdown,
  InlineNotice,
  Input,
  Radio,
  Select,
  Tooltip,
  type InputRef,
  type MenuProps,
} from '@/ui';
import { ChevronDown, ChevronRight, Plus, Trash2, X } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import type { RateLimitScope, RateLimitWindowMode } from '@/services';
import {
  createEmptyModelRateLimitDraft,
  draftToRateLimitConfig,
  findMissingModelIds,
  formatRateLimitValidationError,
  formatSubjectRateLimitChips,
  normalizeModelIds,
  validateModelRateLimitRule,
  type ChannelModelRateLimitDraft,
  type ChannelRateLimitDraft,
  type RateLimitNumericField,
} from '../utils/rateLimitHelpers';
import styles from './ChannelRateLimitFields.module.less';

export interface ChannelRateLimitModelOption {
  id: string;
  name?: string;
  apiId?: string;
}

interface ChannelRateLimitFieldsProps {
  value: ChannelRateLimitDraft;
  onChange: (next: ChannelRateLimitDraft) => void;
  /** Localized validation message; rendered inline and blocks saving in callers. */
  validationError?: string | null;
  /** Denser gaps for the embedded channel-editor form. */
  compact?: boolean;
  /** Label the per-credential scope: plugin channels have accounts, custom channels have API keys. */
  credentialLabel?: 'account' | 'apiKey';
  /** Models offered as autocomplete suggestions for per-model rules; custom ids are accepted too. */
  availableModels?: ChannelRateLimitModelOption[];
  /** Render the additive per-model rules section (only the standalone rate limit modal enables it). */
  showModelRules?: boolean;
  className?: string;
}

type RateLimitNumericValues = Pick<ChannelModelRateLimitDraft, RateLimitNumericField>;

/** Addable rate limit items in their fixed display order. */
type RateLimitDimensionItemKey = 'rpm' | 'rph' | 'rpd' | 'tpm' | 'concurrency';

const DIMENSION_ITEM_ORDER: readonly RateLimitDimensionItemKey[] = [
  'rpm',
  'rph',
  'rpd',
  'tpm',
  'concurrency',
];

const DIMENSION_ITEM_FIELDS: Record<
  RateLimitDimensionItemKey,
  readonly RateLimitNumericField[]
> = {
  rpm: ['rpm'],
  rph: ['rph'],
  rpd: ['rpd'],
  tpm: ['tpm'],
  concurrency: ['maxConcurrent', 'queueSize', 'queueTimeoutMs'],
};

const PRIMARY_FIELD_BY_ITEM: Record<RateLimitDimensionItemKey, RateLimitNumericField> = {
  rpm: 'rpm',
  rph: 'rph',
  rpd: 'rpd',
  tpm: 'tpm',
  concurrency: 'maxConcurrent',
};

const NUMERIC_SIGNATURE_FIELDS: readonly RateLimitNumericField[] = [
  'rpm',
  'rph',
  'rpd',
  'tpm',
  'maxConcurrent',
  'queueSize',
  'queueTimeoutMs',
];

function dimensionItemHasValue(
  source: RateLimitNumericValues,
  key: RateLimitDimensionItemKey,
): boolean {
  return DIMENSION_ITEM_FIELDS[key].some((field) => source[field].trim() !== '');
}

function visibleDimensionItems(
  source: RateLimitNumericValues,
): Set<RateLimitDimensionItemKey> {
  return new Set(
    DIMENSION_ITEM_ORDER.filter((key) => dimensionItemHasValue(source, key)),
  );
}

function numericSignature(source: RateLimitNumericValues): string {
  return NUMERIC_SIGNATURE_FIELDS.map((field) => source[field]).join('\u0001');
}

interface RateLimitDimensionEditorProps {
  source: RateLimitNumericValues;
  onPatch: (patch: Partial<RateLimitNumericValues>) => void;
  windowMode: RateLimitWindowMode;
  onWindowModeChange: (windowMode: RateLimitWindowMode) => void;
  /** Hide the unbounded-queue hint while another validation error is shown. */
  suppressQueueHint?: boolean;
}

/**
 * On-demand rate limit rows shared by the channel defaults and each per-model
 * rule. Renders the always-visible `统计窗口` radio row followed by the
 * `限流规则` row (added dimensions + `Add limit` dropdown). Existing values
 * hydrate the list automatically; new dimensions are picked from the dropdown
 * and focused right away.
 */
const RateLimitDimensionEditor: React.FC<RateLimitDimensionEditorProps> = ({
  source,
  onPatch,
  windowMode,
  onWindowModeChange,
  suppressQueueHint = false,
}) => {
  const { t } = useTranslation();
  const [visibleKeys, setVisibleKeys] = React.useState<Set<RateLimitDimensionItemKey>>(
    () => visibleDimensionItems(source),
  );
  const inputRefs = React.useRef<
    Partial<Record<RateLimitDimensionItemKey, InputRef | null>>
  >({});
  const pendingFocusRef = React.useRef<RateLimitDimensionItemKey | null>(null);
  const sourceSignature = numericSignature(source);
  const lastSignatureRef = React.useRef(sourceSignature);
  const selfSignatureRef = React.useRef<string | null>(null);

  // External draft replacements (status hydration, channel switch) rebuild the
  // visible list from the values; our own edits keep newly added empty rows.
  React.useEffect(() => {
    if (sourceSignature === lastSignatureRef.current) {
      return;
    }
    lastSignatureRef.current = sourceSignature;
    if (selfSignatureRef.current === sourceSignature) {
      selfSignatureRef.current = null;
      return;
    }
    selfSignatureRef.current = null;
    setVisibleKeys(visibleDimensionItems(source));
  }, [source, sourceSignature]);

  React.useEffect(() => {
    const pendingKey = pendingFocusRef.current;
    if (!pendingKey || !visibleKeys.has(pendingKey)) {
      return;
    }
    pendingFocusRef.current = null;
    inputRefs.current[pendingKey]?.focus();
  }, [visibleKeys]);

  const applyPatch = (patch: Partial<RateLimitNumericValues>) => {
    selfSignatureRef.current = numericSignature({ ...source, ...patch });
    onPatch(patch);
  };

  const updateField = (field: RateLimitNumericField, raw: string) => {
    const patch: Partial<RateLimitNumericValues> = {};
    patch[field] = raw;
    applyPatch(patch);
  };

  const addDimension = (key: RateLimitDimensionItemKey) => {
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

  const removeDimension = (key: RateLimitDimensionItemKey) => {
    const patch: Partial<RateLimitNumericValues> = {};
    DIMENSION_ITEM_FIELDS[key].forEach((field) => {
      patch[field] = '';
    });
    applyPatch(patch);
    setVisibleKeys((current) => {
      if (!current.has(key)) {
        return current;
      }
      const next = new Set(current);
      next.delete(key);
      return next;
    });
  };

  const dimensionMeta: Record<RateLimitDimensionItemKey, {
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

  const visibleItems = DIMENSION_ITEM_ORDER.filter((key) => visibleKeys.has(key));
  const availableItems = DIMENSION_ITEM_ORDER.filter((key) => !visibleKeys.has(key));
  const addMenuItems: MenuProps['items'] = availableItems.map((key) => ({
    key,
    label: (
      <span className={styles.addMenuLabel}>
        <span className={styles.addMenuTitle}>{dimensionMeta[key].title}</span>
        <span className={styles.addMenuHint}>{dimensionMeta[key].description}</span>
      </span>
    ),
  }));

  const addLimitButton = availableItems.length > 0 ? (
    <Dropdown
      trigger={['click']}
      menu={{
        items: addMenuItems,
        onClick: ({ key }) => addDimension(key as RateLimitDimensionItemKey),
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

  const windowModeHint = windowMode === 'sliding'
    ? t('plugins.accounts.rateLimit.windowSlidingHint')
    : t('plugins.accounts.rateLimit.windowFixedHint');

  const maxConcurrentValue = Number(source.maxConcurrent.trim() || '0');
  const queueSizeValue = Number(source.queueSize.trim() || '0');
  const showQueueHint = !suppressQueueHint
    && Number.isFinite(maxConcurrentValue)
    && maxConcurrentValue > 0
    && (!Number.isFinite(queueSizeValue) || queueSizeValue <= 0);

  return (
    <>
      <div className={styles.formRow}>
        <span className={styles.rowLabel}>
          {t('plugins.accounts.rateLimit.windowModeLabel')}
        </span>
        <div className={styles.rowControl}>
          <Radio.Group
            className={styles.radioGroup}
            value={windowMode}
            onChange={(event) => (
              onWindowModeChange(event.target.value as RateLimitWindowMode)
            )}
          >
            <Radio value="fixed">{t('plugins.accounts.rateLimit.windowFixed')}</Radio>
            <Radio value="sliding">{t('plugins.accounts.rateLimit.windowSliding')}</Radio>
          </Radio.Group>
          <span className={styles.fieldHint}>{windowModeHint}</span>
        </div>
      </div>
      <div className={styles.formRow}>
        <span className={styles.rowLabel}>
          {t('plugins.accounts.rateLimit.rulesLabel')}
        </span>
        <div className={styles.rowControl}>
          {visibleItems.length === 0 ? (
            <div className={styles.emptyRuleRow}>
              {addLimitButton}
              <span className={styles.fieldHint}>
                {t('plugins.accounts.rateLimit.emptyHint')}
              </span>
            </div>
          ) : (
            <>
              <div className={styles.dimensionList}>
                {visibleItems.map((key) => {
                  const meta = dimensionMeta[key];
                  const primaryField = PRIMARY_FIELD_BY_ITEM[key];
                  return (
                    <div key={key} className={styles.dimensionCard}>
                      <div className={styles.dimensionRow}>
                        <div className={styles.dimensionInfo}>
                          <span className={styles.dimensionTitle}>{meta.title}</span>
                          <span className={styles.dimensionDescription}>
                            {meta.description}
                          </span>
                        </div>
                        <div className={styles.dimensionControl}>
                          <Input
                            ref={(node) => {
                              inputRefs.current[key] = node;
                            }}
                            className={styles.valueInput}
                            value={source[primaryField]}
                            onChange={(event) => updateField(primaryField, event.target.value)}
                            placeholder={t('plugins.accounts.rateLimit.placeholder')}
                            inputMode="numeric"
                            autoComplete="off"
                            aria-label={meta.title}
                          />
                          <span className={styles.unit}>{meta.unit}</span>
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
                          <div className={styles.concurrencyOptions}>
                            <div className={styles.subFieldRow}>
                              <div className={styles.dimensionInfo}>
                                <span className={styles.subFieldLabel}>
                                  {t('plugins.accounts.rateLimit.fields.queueSize')}
                                </span>
                                <span className={styles.dimensionDescription}>
                                  {t('plugins.accounts.rateLimit.queueSizeHint')}
                                </span>
                              </div>
                              <div className={styles.dimensionControl}>
                                <Input
                                  className={styles.valueInput}
                                  value={source.queueSize}
                                  onChange={(event) => (
                                    updateField('queueSize', event.target.value)
                                  )}
                                  placeholder={t('plugins.accounts.rateLimit.placeholder')}
                                  inputMode="numeric"
                                  autoComplete="off"
                                  aria-label={t('plugins.accounts.rateLimit.fields.queueSize')}
                                />
                                <span className={styles.unit} aria-hidden="true" />
                                <span className={styles.removeSlot} aria-hidden="true" />
                              </div>
                            </div>
                            <div className={styles.subFieldRow}>
                              <div className={styles.dimensionInfo}>
                                <span className={styles.subFieldLabel}>
                                  {t('plugins.accounts.rateLimit.fields.queueTimeoutMs')}
                                </span>
                                <span className={styles.dimensionDescription}>
                                  {t('plugins.accounts.rateLimit.queueTimeoutHint')}
                                </span>
                              </div>
                              <div className={styles.dimensionControl}>
                                <Input
                                  className={styles.valueInput}
                                  value={source.queueTimeoutMs}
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
                                <span className={styles.unit} aria-hidden="true" />
                                <span className={styles.removeSlot} aria-hidden="true" />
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
                <div className={styles.addLimitRow}>{addLimitButton}</div>
              ) : null}
            </>
          )}
        </div>
      </div>
    </>
  );
};

/**
 * Single-column rate limit form shared by the standalone rate limit modal.
 * Uses standard horizontal form rows (label left, controls right) for scope,
 * on-demand dimension rows and the hourly/daily window; per-model rules are
 * layered on top of the channel defaults as collapsible cards whose expanded
 * bodies follow the same horizontal row layout.
 */
const ChannelRateLimitFields: React.FC<ChannelRateLimitFieldsProps> = ({
  value,
  onChange,
  validationError = null,
  compact = false,
  credentialLabel = 'account',
  availableModels = [],
  showModelRules = false,
  className,
}) => {
  const { t } = useTranslation();
  const [expandedRuleIds, setExpandedRuleIds] = React.useState<Set<string>>(
    () => new Set(),
  );

  const updateModelRule = (
    ruleId: string,
    patch: Partial<ChannelModelRateLimitDraft>,
  ) => {
    onChange({
      ...value,
      modelRules: value.modelRules.map((rule) => (
        rule.id === ruleId ? { ...rule, ...patch } : rule
      )),
    });
  };

  const addModelRule = () => {
    const nextRule = createEmptyModelRateLimitDraft({
      scope: value.scope,
      windowMode: value.windowMode,
    });
    setExpandedRuleIds((current) => {
      const next = new Set(current);
      next.add(nextRule.id);
      return next;
    });
    onChange({ ...value, modelRules: [...value.modelRules, nextRule] });
  };

  const removeModelRule = (ruleId: string) => {
    onChange({
      ...value,
      modelRules: value.modelRules.filter((rule) => rule.id !== ruleId),
    });
  };

  const toggleModelRule = (ruleId: string) => {
    setExpandedRuleIds((current) => {
      const next = new Set(current);
      if (next.has(ruleId)) {
        next.delete(ruleId);
      } else {
        next.add(ruleId);
      }
      return next;
    });
  };

  const modelRuleErrors = React.useMemo(() => {
    const errors = new Map<string, string>();
    value.modelRules.forEach((rule, index) => {
      const message = formatRateLimitValidationError(
        t,
        validateModelRateLimitRule(value, index),
      );
      if (message) {
        errors.set(rule.id, message);
      }
    });
    return errors;
  }, [t, value]);

  // Keep only existing rule ids expanded and auto-expand any rule that has a
  // validation error so the offending fields are visible immediately.
  React.useEffect(() => {
    const existingIds = new Set(value.modelRules.map((rule) => rule.id));
    const erroredIds = value.modelRules
      .filter((rule) => modelRuleErrors.has(rule.id))
      .map((rule) => rule.id);
    setExpandedRuleIds((current) => {
      let changed = false;
      const next = new Set<string>();
      current.forEach((id) => {
        if (existingIds.has(id)) {
          next.add(id);
        } else {
          changed = true;
        }
      });
      erroredIds.forEach((id) => {
        if (!next.has(id)) {
          next.add(id);
          changed = true;
        }
      });
      return changed ? next : current;
    });
  }, [modelRuleErrors, value.modelRules]);

  const describeScope = (scope: RateLimitScope): string => {
    if (scope === 'channel') {
      return t('plugins.accounts.rateLimit.scopeChannelHint');
    }
    return credentialLabel === 'apiKey'
      ? t('plugins.accounts.rateLimit.scopeApiKeyHint')
      : t('plugins.accounts.rateLimit.scopeAccountHint');
  };

  const renderScopeControl = (
    scope: RateLimitScope,
    onScopeChange: (scope: RateLimitScope) => void,
  ) => (
    <div className={styles.rowControl}>
      <Radio.Group
        className={styles.radioGroup}
        value={scope}
        onChange={(event) => onScopeChange(event.target.value as RateLimitScope)}
      >
        <Radio value="channel">{t('plugins.accounts.rateLimit.scopeChannel')}</Radio>
        <Radio value="per_credential">
          {credentialLabel === 'apiKey'
            ? t('plugins.accounts.rateLimit.scopeApiKey')
            : t('plugins.accounts.rateLimit.scopeAccount')}
        </Radio>
      </Radio.Group>
      <span className={styles.fieldHint}>{describeScope(scope)}</span>
    </div>
  );

  const chipLabels = React.useMemo(() => ({
    concurrency: t('plugins.accounts.rateLimit.dimension.concurrency'),
  }), [t]);

  const summarizeModelRule = (rule: ChannelModelRateLimitDraft): string => {
    const ruleConfig = draftToRateLimitConfig({
      scope: rule.scope,
      windowMode: rule.windowMode,
      rpm: rule.rpm,
      rph: rule.rph,
      rpd: rule.rpd,
      tpm: rule.tpm,
      maxConcurrent: rule.maxConcurrent,
      queueSize: rule.queueSize,
      queueTimeoutMs: rule.queueTimeoutMs,
      modelRules: [],
    });
    return formatSubjectRateLimitChips(ruleConfig, null, chipLabels)
      .map((chip) => chip.text)
      .join(' · ');
  };

  const buildModelOptions = (rule: ChannelModelRateLimitDraft) => {
    const usedByOthers = new Set(
      value.modelRules
        .filter((other) => other.id !== rule.id)
        .flatMap((other) => normalizeModelIds(other.modelIds).map((id) => id.toLowerCase())),
    );
    const seen = new Set<string>();
    const options: Array<{ value: string; label: string }> = [];
    for (const model of availableModels) {
      const id = model.id.trim();
      if (!id) {
        continue;
      }
      const key = id.toLowerCase();
      if (usedByOthers.has(key) || seen.has(key)) {
        continue;
      }
      seen.add(key);
      const name = model.name?.trim();
      options.push({
        value: id,
        label: name && name !== id ? `${name} (${id})` : id,
      });
    }
    return options;
  };

  const renderRuleModelIds = (modelIds: string[]) => {
    if (modelIds.length === 0) {
      return (
        <span className={styles.modelRuleIdPlaceholder}>
          {t('plugins.accounts.rateLimit.modelRuleSelectModel')}
        </span>
      );
    }
    const visibleModelIds = modelIds.slice(0, 2);
    const overflowCount = modelIds.length - visibleModelIds.length;
    return (
      <span className={styles.modelRuleIds}>
        {visibleModelIds.map((modelId) => (
          <span key={modelId} className={styles.modelRuleModelChip} title={modelId}>
            {modelId}
          </span>
        ))}
        {overflowCount > 0 ? (
          <Tooltip
            title={(
              <span className={styles.modelRuleTooltipList}>
                {modelIds.join('\n')}
              </span>
            )}
          >
            <span className={styles.modelRuleMoreChip}>+{overflowCount}</span>
          </Tooltip>
        ) : null}
      </span>
    );
  };

  return (
    <div
      className={[styles.fields, compact ? styles.compact : '', className]
        .filter(Boolean)
        .join(' ')}
    >
      <div className={styles.formRow}>
        <span className={styles.rowLabel}>
          {t('plugins.accounts.rateLimit.scopeLabel')}
        </span>
        {renderScopeControl(
          value.scope,
          (scope) => onChange({ ...value, scope }),
        )}
      </div>
      <RateLimitDimensionEditor
        source={value}
        onPatch={(patch) => onChange({ ...value, ...patch })}
        windowMode={value.windowMode}
        onWindowModeChange={(windowMode) => onChange({ ...value, windowMode })}
        suppressQueueHint={Boolean(validationError)}
      />
      {validationError ? (
        <InlineNotice type="error" title={validationError} />
      ) : null}

      {showModelRules ? (
        <div className={styles.modelRulesSection}>
          <div className={styles.modelRulesHeader}>
            <div className={styles.modelRulesTitle}>
              <span className={styles.modelRulesTitleText}>
                {t('plugins.accounts.rateLimit.modelRulesTitle')}
              </span>
              <span className={styles.modelRuleCount}>
                {value.modelRules.length}
              </span>
            </div>
            <AppButton
              size="sm"
              variant="subtle"
              icon={<Plus size={13} aria-hidden="true" />}
              onClick={addModelRule}
            >
              {t('plugins.accounts.rateLimit.addModelRule')}
            </AppButton>
          </div>
          {value.modelRules.length === 0 ? (
            <span className={styles.fieldHint}>
              {t('plugins.accounts.rateLimit.modelRulesEmpty')}
            </span>
          ) : (
            <div className={styles.modelRuleList}>
              {value.modelRules.map((rule) => {
                const expanded = expandedRuleIds.has(rule.id);
                const ruleError = modelRuleErrors.get(rule.id) ?? null;
                const modelIds = normalizeModelIds(rule.modelIds);
                const summary = summarizeModelRule(rule);
                const modelOptions = buildModelOptions(rule);
                const missingModelIds = findMissingModelIds(modelIds, availableModels);
                return (
                  <div key={rule.id} className={styles.modelRuleCard}>
                    <div className={styles.modelRuleHeader}>
                      <button
                        type="button"
                        className={styles.modelRuleToggle}
                        aria-expanded={expanded}
                        onClick={() => toggleModelRule(rule.id)}
                      >
                        {renderRuleModelIds(modelIds)}
                        {missingModelIds.length > 0 ? (
                          <Tooltip
                            title={t('plugins.accounts.rateLimit.modelRuleMissingTooltip', {
                              models: missingModelIds.join(', '),
                            })}
                          >
                            <span className={styles.modelRuleMissingBadge}>
                              {t('plugins.accounts.rateLimit.modelRuleMissingBadge', {
                                count: missingModelIds.length,
                              })}
                            </span>
                          </Tooltip>
                        ) : null}
                        <span className={styles.modelRuleSummary}>
                          {summary || t('plugins.accounts.rateLimit.modelRuleNoLimit')}
                        </span>
                        <span className={styles.modelRuleChevron} aria-hidden="true">
                          {expanded
                            ? <ChevronDown size={13} />
                            : <ChevronRight size={13} />}
                        </span>
                      </button>
                      <AppIconButton
                        icon={<Trash2 size={13} aria-hidden="true" />}
                        title={t('plugins.accounts.rateLimit.removeModelRule')}
                        aria-label={t('plugins.accounts.rateLimit.removeModelRule')}
                        onClick={() => removeModelRule(rule.id)}
                      />
                    </div>
                    {expanded ? (
                      <div className={styles.modelRuleBody}>
                        <div className={styles.formRow}>
                          <span className={styles.rowLabel}>
                            {t('plugins.accounts.rateLimit.modelIdsLabel')}
                          </span>
                          <div className={styles.rowControl}>
                            <Select<string[]>
                              mode="tags"
                              optionLabelProp="value"
                              className={styles.modelRuleModelInput}
                              value={modelIds}
                              options={modelOptions}
                              onChange={(nextValue) => updateModelRule(rule.id, {
                                modelIds: normalizeModelIds(nextValue ?? []),
                              })}
                              showSearch={{
                                filterOption: (inputValue, option) => {
                                  const query = inputValue.trim().toLowerCase();
                                  if (!query) {
                                    return true;
                                  }
                                  const optionValue = String(option?.value ?? '').toLowerCase();
                                  const optionLabel = String(option?.label ?? '').toLowerCase();
                                  return optionValue.includes(query)
                                    || optionLabel.includes(query);
                                },
                              }}
                              placeholder={t('plugins.accounts.rateLimit.modelIdsPlaceholder')}
                              aria-label={t('plugins.accounts.rateLimit.modelIdsLabel')}
                              allowClear
                            />
                            <span className={styles.fieldHint}>
                              {t('plugins.accounts.rateLimit.modelIdsHint')}
                            </span>
                            {missingModelIds.length > 0 ? (
                              <InlineNotice
                                type="warning"
                                title={t('plugins.accounts.rateLimit.modelIdsMissingNotice', {
                                  models: missingModelIds.join(', '),
                                })}
                              />
                            ) : null}
                          </div>
                        </div>
                        <div className={styles.formRow}>
                          <span className={styles.rowLabel}>
                            {t('plugins.accounts.rateLimit.scopeLabel')}
                          </span>
                          {renderScopeControl(
                            rule.scope,
                            (scope) => updateModelRule(rule.id, { scope }),
                          )}
                        </div>
                        <RateLimitDimensionEditor
                          source={rule}
                          onPatch={(patch) => updateModelRule(rule.id, patch)}
                          windowMode={rule.windowMode}
                          onWindowModeChange={(windowMode) => (
                            updateModelRule(rule.id, { windowMode })
                          )}
                          suppressQueueHint={Boolean(ruleError)}
                        />
                        {ruleError ? (
                          <InlineNotice type="error" title={ruleError} />
                        ) : null}
                      </div>
                    ) : null}
                  </div>
                );
              })}
            </div>
          )}
        </div>
      ) : null}
    </div>
  );
};

export default ChannelRateLimitFields;
