import React from 'react';
import { App, Input, InputNumber, Modal, Select, Switch, Tooltip } from 'antd';
import { Filter, Plus, Save, Search, Trash2, TriangleAlert, X } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import FieldHelp from '@/components/common/FieldHelp';
import ImeSafeAutoComplete from '@/components/common/ImeSafeAutoComplete';
import {
  upsertPluginModelRoute,
  type ModelRouteConditionLogic,
  type ModelRouteLoadBalancerStrategy,
  type ModelRouteStickyMode,
  type PluginModelRouteRecord,
  type PluginProviderRow,
} from '@/services';
import {
  isCustomChannelProvider,
  normalizeChannelTags,
} from '../utils/customChannelHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  computePriorityWeightPreview,
  convertModelRouteTargetWhenDraftToSingleGroup,
  countModelRouteConditions,
  createEmptyModelRouteTargetWhenDraft,
  draftFromTargetWhen,
  filterModelRoutePreviewGroups,
  flattenModelRouteConditions,
  formatModelRouteConditionSummary,
  getAllowedOperatorsForConditionField,
  getDefaultConditionItemForField,
  getNextModelRouteTargetDefaults,
  inferPluginProtocolLabel,
  isBuiltinModelRouteDeveloper,
  MODEL_DEVELOPER_BRAND,
  MODEL_ROUTE_CONDITION_FIELD_KEYS,
  MODEL_ROUTE_HEADER_SUGGESTIONS,
  MODEL_ROUTE_REQUEST_FORMATS,
  modelRouteConditionBooleanLabel,
  modelRouteConditionFieldLabel,
  modelRouteConditionOperatorLabel,
  modelRouteDeveloperLabel,
  resolveModelRouteDeveloper,
  resolveModelRouteTargetChannelStatus,
  resolveModelRouteTargetModelIdFromInput,
  resolveModelRouteTargetModelInputValue,
  resolveModelRouteTargetStatus,
  sortModelRouteTargets,
  targetWhenFromDraft,
  validateModelRouteTargetWhen,
  type ModelRouteChannelAvailability,
  type ModelRouteConditionDraft,
  type ModelRouteConditionFieldKey,
  type ModelRouteTargetWhenDraft,
  type ModelRouteTargetWhenValidationError,
  type ModelRouteTargetChannelStatus,
} from '../utils/modelRouteHelpers';
import PluginIcon from './PluginIcon';
import modalStyles from './PluginModals.module.less';
import styles from './ModelRouterModals.module.less';

const MODEL_ROUTE_REASONING_EFFORT_SUGGESTIONS = [
  'none',
  'minimal',
  'low',
  'medium',
  'high',
  'xhigh',
  'max',
] as const;

/** Suggestion lists shared by every condition row; free text stays allowed. */
const conditionHeaderNameOptions = MODEL_ROUTE_HEADER_SUGGESTIONS.map((value) => ({ value }));
const conditionRequestFormatOptions = MODEL_ROUTE_REQUEST_FORMATS.map((value) => ({
  value,
  label: value,
}));
const conditionReasoningEffortOptions = MODEL_ROUTE_REASONING_EFFORT_SUGGESTIONS.map(
  (value) => ({ value }),
);

interface DraftTarget {
  /** Stable React key; never written to the backend. */
  key: string;
  id: string | null;
  /** Stored plugin spec, kept so a missing channel does not lose it on save. */
  pluginSpec: string;
  providerId: string;
  targetModel: string;
  priority: number;
  weight: number;
  enabled: boolean;
  when: ModelRouteTargetWhenDraft;
}

interface ModelRouteAssociationsModalProps {
  open: boolean;
  /** The route whose upstream channel chain is edited. */
  route: PluginModelRouteRecord | null;
  providers: PluginProviderRow[];
  /** True while the opener refreshes channels; the picker shows progress. */
  providersReloading?: boolean;
  /**
   * Channel enablement, account counts and the merged channel id set. Rules
   * referencing unusable channels stay editable but are flagged and skipped.
   */
  channelAvailability: ModelRouteChannelAvailability;
  onClose: () => void;
  onSaved: (route: PluginModelRouteRecord) => void;
}

interface TargetConditionPanelProps {
  /** DOM id referenced by the row toggle's `aria-controls`. */
  id: string;
  when: ModelRouteTargetWhenDraft;
  error?: string;
  onChange: (update: (when: ModelRouteTargetWhenDraft) => ModelRouteTargetWhenDraft) => void;
}

/**
 * Inline condition gate editor below one upstream rule.
 *
 * Stored trees this single-group editor cannot represent stay read-only until
 * the user explicitly converts them, so no condition is ever dropped silently.
 */
const TargetConditionPanel: React.FC<TargetConditionPanelProps> = ({
  id,
  when,
  error,
  onChange,
}) => {
  const { t } = useTranslation();

  const conditionFieldOptions = React.useMemo(
    () => MODEL_ROUTE_CONDITION_FIELD_KEYS.map((field) => ({
      value: field,
      label: modelRouteConditionFieldLabel(field, t),
    })),
    [t],
  );

  const conditionLogicOptions = React.useMemo<Array<{
    value: ModelRouteConditionLogic;
    label: string;
  }>>(() => [
    { value: 'and', label: t('plugins.routes.conditions.logicAnd') },
    { value: 'or', label: t('plugins.routes.conditions.logicOr') },
  ], [t]);

  const savedWhen = targetWhenFromDraft(when);
  const conditionSummary = formatModelRouteConditionSummary(savedWhen?.condition, t);
  const hasDailyTimeCondition = flattenModelRouteConditions(savedWhen?.condition)
    .some((condition) => condition.field === 'daily_time')
    || when.conditions.some((condition) => condition.field === 'daily_time');

  const patchConditionItem = (
    index: number,
    patch: Partial<ModelRouteConditionDraft>,
  ) => {
    onChange((current) => ({
      ...current,
      conditions: current.conditions.map((item, itemIndex) => (
        itemIndex === index ? { ...item, ...patch } : item
      )),
    }));
  };

  const replaceConditionItem = (index: number, nextItem: ModelRouteConditionDraft) => {
    onChange((current) => ({
      ...current,
      conditions: current.conditions.map((item, itemIndex) => (
        itemIndex === index ? nextItem : item
      )),
    }));
  };

  const renderValueControl = (condition: ModelRouteConditionDraft, index: number) => {
    const fieldLabel = modelRouteConditionFieldLabel(condition.field, t);
    switch (condition.field) {
      case 'prompt_tokens':
        return (
          <InputNumber
            className={styles.conditionValueControl}
            min={0}
            precision={0}
            value={typeof condition.value === 'number' ? condition.value : null}
            placeholder={t('plugins.routes.conditions.promptTokensPlaceholder')}
            aria-label={fieldLabel}
            onChange={(value) => patchConditionItem(index, {
              value: typeof value === 'number' ? value : null,
            })}
          />
        );
      case 'stream':
      case 'has_image':
      case 'has_video':
      case 'has_document':
      case 'has_audio':
        return (
          // antd options only accept string/number raw values, so the boolean
          // draft is mapped through `true`/`false` tokens at this boundary.
          <Select
            className={styles.conditionValueControl}
            popupMatchSelectWidth={false}
            value={typeof condition.value === 'boolean'
              ? String(condition.value)
              : undefined}
            options={[
              { value: 'true', label: modelRouteConditionBooleanLabel(true, t) },
              { value: 'false', label: modelRouteConditionBooleanLabel(false, t) },
            ]}
            aria-label={fieldLabel}
            onChange={(value) => patchConditionItem(index, { value: value === 'true' })}
          />
        );
      case 'request_format':
        return (
          <Select<string>
            className={`${styles.conditionValueControl} ${styles.conditionValueWide}`}
            popupMatchSelectWidth={false}
            value={typeof condition.value === 'string' ? condition.value : undefined}
            options={conditionRequestFormatOptions}
            aria-label={fieldLabel}
            onChange={(value) => patchConditionItem(index, { value })}
          />
        );
      case 'reasoning_effort':
        return (
          <ImeSafeAutoComplete
            className={`${styles.conditionValueControl} ${styles.conditionValueWide}`}
            value={typeof condition.value === 'string' ? condition.value : ''}
            options={conditionReasoningEffortOptions}
            aria-label={fieldLabel}
            onChange={(value: string) => patchConditionItem(index, { value: value ?? '' })}
          />
        );
      case 'daily_time':
        return (
          <Input
            className={styles.conditionValueControl}
            value={typeof condition.value === 'string' ? condition.value : ''}
            placeholder="22:00-06:00"
            aria-label={fieldLabel}
            onChange={(event) => patchConditionItem(index, { value: event.target.value })}
          />
        );
      default:
        return (
          <Input
            className={`${styles.conditionValueControl} ${styles.conditionValueWide}`}
            value={typeof condition.value === 'string' ? condition.value : ''}
            placeholder={t('plugins.routes.conditions.headerValuePlaceholder')}
            aria-label={fieldLabel}
            onChange={(event) => patchConditionItem(index, { value: event.target.value })}
          />
        );
    }
  };

  return (
    <div className={styles.conditionPanel} id={id}>
      <div className={styles.conditionToolbar}>
        <label className={styles.conditionSwitchGroup}>
          <Switch
            size="small"
            checked={when.enabled}
            aria-label={t('plugins.routes.conditions.enabled')}
            onChange={(checked) => onChange((current) => ({ ...current, enabled: checked }))}
          />
          <span className={styles.conditionToolbarLabel}>
            {t('plugins.routes.conditions.enabled')}
          </span>
        </label>
        {when.nested ? null : (
          <>
            <div className={styles.conditionLogicGroup}>
              <span className={styles.conditionToolbarLabel}>
                {t('plugins.routes.conditions.logic')}
              </span>
              <Select<ModelRouteConditionLogic>
                className={styles.conditionLogicSelect}
                popupMatchSelectWidth={false}
                value={when.logic}
                options={conditionLogicOptions}
                aria-label={t('plugins.routes.conditions.logic')}
                onChange={(logic) => onChange((current) => ({ ...current, logic }))}
              />
            </div>
            <button
              type="button"
              className={`${modalStyles.actionButton} ${styles.conditionContentButton}`}
              onClick={() => onChange((current) => ({
                ...current,
                conditions: [
                  ...current.conditions,
                  getDefaultConditionItemForField('prompt_tokens'),
                ],
              }))}
            >
              <Plus size={14} aria-hidden="true" />
              <span>{t('plugins.routes.conditions.addCondition')}</span>
            </button>
          </>
        )}
      </div>

      {when.nested ? (
        <>
          <div className={styles.inlineWarning} role="status">
            <TriangleAlert size={13} aria-hidden="true" />
            <span>{t('plugins.routes.conditions.nestedHint')}</span>
          </div>
          <div className={styles.conditionReadonly}>
            <span className={styles.conditionReadonlyLabel}>
              {t('plugins.routes.conditions.readonlySummary')}
            </span>
            <span>{conditionSummary || '—'}</span>
          </div>
          <button
            type="button"
            className={`${modalStyles.actionButton} ${styles.conditionContentButton}`}
            onClick={() => onChange(
              (current) => convertModelRouteTargetWhenDraftToSingleGroup(current),
            )}
          >
            <span>{t('plugins.routes.conditions.convertToSingleGroup')}</span>
          </button>
        </>
      ) : (
        <>
          <div className={styles.conditionRows}>
            {when.conditions.length === 0 ? (
              <div className={styles.conditionEmptyHint}>
                {t('plugins.routes.conditions.emptyHint')}
              </div>
            ) : null}
            {when.conditions.map((condition, index) => (
              <div key={`${condition.field}-${index}`} className={styles.conditionRow}>
                <Select<ModelRouteConditionFieldKey>
                  className={styles.conditionFieldSelect}
                  popupMatchSelectWidth={false}
                  value={condition.field}
                  options={conditionFieldOptions}
                  aria-label={t('plugins.routes.conditions.fieldLabel')}
                  onChange={(nextField) => replaceConditionItem(
                    index,
                    getDefaultConditionItemForField(nextField),
                  )}
                />
                {condition.field === 'request_header' ? (
                  <ImeSafeAutoComplete
                    className={styles.conditionHeaderInput}
                    value={condition.headerName}
                    options={conditionHeaderNameOptions}
                    placeholder={t('plugins.routes.conditions.headerNamePlaceholder')}
                    aria-label={t('plugins.routes.conditions.headerNamePlaceholder')}
                    onChange={(value: string) => patchConditionItem(index, {
                      headerName: value ?? '',
                    })}
                  />
                ) : null}
                <Select
                  className={styles.conditionOperatorSelect}
                  popupMatchSelectWidth={false}
                  value={condition.operator}
                  options={getAllowedOperatorsForConditionField(condition.field).map(
                    (operator) => ({
                      value: operator,
                      label: modelRouteConditionOperatorLabel(operator, t),
                    }),
                  )}
                  aria-label={t('plugins.routes.conditions.operatorLabel')}
                  onChange={(operator) => patchConditionItem(index, { operator })}
                />
                {renderValueControl(condition, index)}
                <Tooltip title={t('plugins.routes.conditions.removeCondition')}>
                  <span className={styles.iconTooltipHost}>
                    <button
                      type="button"
                      className={modalStyles.iconButton}
                      aria-label={t('plugins.routes.conditions.removeCondition')}
                      onClick={() => onChange((current) => ({
                        ...current,
                        conditions: current.conditions.filter(
                          (_item, itemIndex) => itemIndex !== index,
                        ),
                      }))}
                    >
                      <X size={14} aria-hidden="true" />
                    </button>
                  </span>
                </Tooltip>
              </div>
            ))}
          </div>
          {hasDailyTimeCondition ? (
            <div className={styles.conditionHint}>
              {t('plugins.routes.conditions.dailyTimeHint')}
            </div>
          ) : null}
        </>
      )}

      {error ? (
        <div className={styles.conditionError} role="alert">
          {error}
        </div>
      ) : null}
    </div>
  );
};

const ModelRouteAssociationsModal: React.FC<ModelRouteAssociationsModalProps> = ({
  open,
  route,
  providers,
  providersReloading = false,
  channelAvailability,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();

  const keySeqRef = React.useRef(0);
  const lastInitRef = React.useRef<string | null>(null);

  const nextKey = () => {
    keySeqRef.current += 1;
    return `rule-${keySeqRef.current}`;
  };

  const [strategy, setStrategy] = React.useState<ModelRouteLoadBalancerStrategy>('default');
  const [stickyMode, setStickyMode] = React.useState<ModelRouteStickyMode>('default');
  const [targets, setTargets] = React.useState<DraftTarget[]>([]);
  const [previewFilter, setPreviewFilter] = React.useState('');
  const [saving, setSaving] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);
  const [expandedConditionKeys, setExpandedConditionKeys] = React.useState<Set<string>>(
    () => new Set(),
  );
  const [conditionErrors, setConditionErrors] = React.useState<Record<string, string>>({});

  React.useEffect(() => {
    if (!open) {
      lastInitRef.current = null;
      return;
    }
    if (!route) {
      return;
    }
    if (lastInitRef.current === route.id) {
      return;
    }
    lastInitRef.current = route.id;
    setStrategy(route.loadBalancerStrategy);
    setStickyMode(route.stickyMode);
    setTargets(sortModelRouteTargets(route.targets.map((target) => ({
      key: nextKey(),
      id: target.id,
      pluginSpec: target.pluginSpec,
      providerId: target.providerId,
      targetModel: target.targetModel,
      priority: target.priority,
      weight: target.weight,
      enabled: target.enabled,
      when: draftFromTargetWhen(target.when),
    }))));
    setPreviewFilter('');
    setSaving(false);
    setFormError(null);
    setExpandedConditionKeys(new Set());
    setConditionErrors({});
  }, [open, route]);

  const providerById = React.useMemo(
    () => new Map(providers.map((provider) => [provider.id, provider])),
    [providers],
  );

  const providerNameById = React.useMemo(
    () => new Map(providers.map((provider) => [provider.id, provider.name || provider.id])),
    [providers],
  );

  const previewFilterProviderNameById = React.useMemo(
    () => new Map(providers.map((provider) => [
      provider.id,
      [provider.name || provider.id, ...normalizeChannelTags(provider.tags)].join(' '),
    ])),
    [providers],
  );

  const availableProviders = React.useMemo(
    () => providers.filter((provider) => (
      resolveModelRouteTargetChannelStatus(provider.id, channelAvailability) === 'available'
    )),
    [channelAvailability, providers],
  );

  const availableProviderIds = React.useMemo(
    () => new Set(availableProviders.map((provider) => provider.id)),
    [availableProviders],
  );

  const resolveChannelStatus = React.useCallback(
    (providerId: string): ModelRouteTargetChannelStatus => (
      resolveModelRouteTargetChannelStatus(providerId, channelAvailability)
    ),
    [channelAvailability],
  );

  const previewGroups = React.useMemo(
    () => computePriorityWeightPreview(targets, (target) => {
      // A channel that is missing only because the list is still reloading is
      // provisional, not unavailable; keep it in the weight denominator.
      const provider = providerById.get(target.providerId);
      if (!provider && providersReloading) {
        return true;
      }
      const targetStatus = resolveModelRouteTargetStatus(target, channelAvailability);
      if (providersReloading && targetStatus === 'model_missing') {
        return true;
      }
      return targetStatus === 'available';
    }),
    [channelAvailability, providerById, providersReloading, targets],
  );

  const filteredPreviewGroups = React.useMemo(
    () => filterModelRoutePreviewGroups(
      previewGroups,
      previewFilter,
      previewFilterProviderNameById,
    ),
    [previewFilter, previewFilterProviderNameById, previewGroups],
  );

  const allRulesDisabled = targets.length > 0
    && targets.every((target) => !target.enabled);
  const enabledTargets = targets.filter((target) => target.enabled);
  const showEmptyRulesHint = Boolean(route?.enabled) && targets.length === 0;
  const showAllDisabledHint = Boolean(route?.enabled) && allRulesDisabled;
  // Enabled rules whose channels or upstream models are all unavailable cannot
  // serve any request; saving now hides the model from the catalog and fails calls.
  const showAllChannelsUnavailableHint = Boolean(route?.enabled)
    && enabledTargets.some((target) => target.providerId.trim().length > 0)
    && !providersReloading
    && enabledTargets.every(
      (target) => !target.providerId.trim()
        || resolveModelRouteTargetStatus(target, channelAvailability) !== 'available',
    );

  const baseProviderOptions = React.useMemo(
    () => availableProviders.map((provider) => ({
      value: provider.id,
      label: provider.name || provider.id,
    })),
    [availableProviders],
  );

  const strategyOptions = React.useMemo<Array<{
    value: ModelRouteLoadBalancerStrategy;
    label: string;
  }>>(() => [
    { value: 'default', label: t('plugins.routes.strategy.default') },
    { value: 'adaptive', label: t('plugins.routes.strategy.adaptive') },
    { value: 'weighted_round_robin', label: t('plugins.routes.strategy.weightedRoundRobin') },
    { value: 'failover', label: t('plugins.routes.strategy.failover') },
  ], [t]);

  const stickyOptions = React.useMemo<Array<{
    value: ModelRouteStickyMode;
    label: string;
  }>>(() => [
    { value: 'default', label: t('plugins.routes.sticky.default') },
    {
      value: 'prefer_previous_channel',
      label: t('plugins.routes.sticky.preferPreviousChannelOption'),
    },
    {
      value: 'prefer_previous_within_priority',
      label: t('plugins.routes.sticky.preferPreviousWithinPriorityOption'),
    },
    { value: 'disabled', label: t('plugins.routes.sticky.disabled') },
  ], [t]);

  const updateTarget = (key: string, patch: Partial<DraftTarget>) => {
    setTargets((current) => current.map((target) => (
      target.key === key ? { ...target, ...patch } : target
    )));
  };

  const reorderTargets = () => {
    setTargets((current) => {
      const sorted = sortModelRouteTargets(current);
      const unchanged = sorted.length === current.length
        && sorted.every((item, index) => item === current[index]);
      return unchanged ? current : sorted;
    });
  };

  // Defer blur sorting past rc-input-number's wrapper onBlur, which flushes
  // out-of-range values via onChange after the inner <input> onBlur fires.
  const scheduleReorderTargets = () => {
    queueMicrotask(reorderTargets);
  };

  const clearConditionError = (key: string) => {
    setConditionErrors((current) => {
      if (!(key in current)) {
        return current;
      }
      const next = { ...current };
      delete next[key];
      return next;
    });
  };

  /**
   * Apply one draft transform to a rule's condition gate.
   *
   * Every edit clears the rule's stored validation error so a fixed row stops
   * showing stale copy before the next save.
   */
  const patchTargetWhen = (
    key: string,
    update: (when: ModelRouteTargetWhenDraft) => ModelRouteTargetWhenDraft,
  ) => {
    setTargets((current) => current.map((target) => (
      target.key === key ? { ...target, when: update(target.when) } : target
    )));
    clearConditionError(key);
  };

  const toggleConditionPanel = (key: string) => {
    setExpandedConditionKeys((current) => {
      const next = new Set(current);
      if (next.has(key)) {
        next.delete(key);
      } else {
        next.add(key);
      }
      return next;
    });
  };

  const handleAddRule = () => {
    setTargets((current) => {
      const defaults = getNextModelRouteTargetDefaults(current);
      return [...current, {
        key: nextKey(),
        id: null,
        pluginSpec: availableProviders[0]?.spec ?? '',
        providerId: availableProviders[0]?.id ?? '',
        targetModel: '',
        priority: defaults.priority,
        weight: defaults.weight,
        enabled: true,
        when: createEmptyModelRouteTargetWhenDraft(),
      }];
    });
  };

  const handleRemoveRule = (key: string) => {
    setTargets((current) => current.filter((target) => target.key !== key));
    setExpandedConditionKeys((current) => {
      if (!current.has(key)) {
        return current;
      }
      const next = new Set(current);
      next.delete(key);
      return next;
    });
    clearConditionError(key);
  };

  const describeConditionError = (
    error: ModelRouteTargetWhenValidationError,
  ): string => {
    const values = error.index == null ? undefined : { index: error.index + 1 };
    switch (error.code) {
      case 'noConditions':
        return t('plugins.routes.conditions.errors.noConditions');
      case 'operator':
        return t('plugins.routes.conditions.errors.operator', values);
      case 'promptTokens':
        return t('plugins.routes.conditions.errors.promptTokens', values);
      case 'boolean':
        return t('plugins.routes.conditions.errors.boolean', values);
      case 'requestFormat':
        return t('plugins.routes.conditions.errors.requestFormat', values);
      case 'reasoningEffort':
        return t('plugins.routes.conditions.errors.reasoningEffort', values);
      case 'dailyTimeFormat':
        return t('plugins.routes.conditions.errors.dailyTimeFormat', values);
      case 'dailyTimeRange':
        return t('plugins.routes.conditions.errors.dailyTimeRange', values);
      case 'headerName':
        return t('plugins.routes.conditions.errors.headerName', values);
      case 'headerValue':
        return t('plugins.routes.conditions.errors.headerValue', values);
    }
  };

  const handleSave = async () => {
    if (!route) {
      return;
    }
    const orderedTargets = sortModelRouteTargets(targets);
    if (orderedTargets.some((target, index) => target !== targets[index])) {
      setTargets(orderedTargets);
    }
    if (orderedTargets.some((target) => !target.providerId || !target.targetModel.trim())) {
      setFormError(t('plugins.routes.editor.targetIncomplete'));
      return;
    }
    if (orderedTargets.some((target) => (
      !Number.isFinite(target.weight) || target.weight < 1 || target.weight > 1000
    ))) {
      setFormError(t('plugins.routes.editor.weightRange'));
      return;
    }

    const nextConditionErrors: Record<string, string> = {};
    const nextExpandedConditionKeys = new Set(expandedConditionKeys);
    let firstConditionFormError: string | null = null;
    let firstErrorTargetKey: string | null = null;
    for (let index = 0; index < orderedTargets.length; index += 1) {
      const target = orderedTargets[index];
      if (!target.when.enabled) {
        continue;
      }
      const validationError = validateModelRouteTargetWhen(target.when);
      if (!validationError) {
        continue;
      }
      const conditionErrorMessage = describeConditionError(validationError);
      nextConditionErrors[target.key] = conditionErrorMessage;
      nextExpandedConditionKeys.add(target.key);
      if (!firstConditionFormError) {
        firstConditionFormError = t('plugins.routes.conditions.errors.rule', {
          rule: index + 1,
          message: conditionErrorMessage,
        });
        firstErrorTargetKey = target.key;
      }
    }
    if (firstConditionFormError) {
      setConditionErrors(nextConditionErrors);
      setExpandedConditionKeys(nextExpandedConditionKeys);
      setFormError(firstConditionFormError);
      // The error panel may mount in this same commit; wait one frame so the
      // inline message is visible instead of only the summary at the bottom
      // of the dialog.
      const errorTargetKey = firstErrorTargetKey;
      if (errorTargetKey) {
        window.requestAnimationFrame(() => {
          const panel = document.getElementById(`condition-panel-${errorTargetKey}`);
          if (!panel) {
            return;
          }
          const alert = panel.querySelector<HTMLElement>('[role="alert"]');
          (alert ?? panel).scrollIntoView({ block: 'nearest', behavior: 'smooth' });
        });
      }
      return;
    }
    setConditionErrors({});

    setSaving(true);
    setFormError(null);
    try {
      const saved = await upsertPluginModelRoute({
        id: route.id,
        modelId: route.modelId,
        loadBalancerStrategy: strategy,
        stickyMode,
        targets: orderedTargets.map((target) => ({
          id: target.id,
          // Prefer the live row's spec; fall back to the stored one so saving a
          // rule whose plugin channel is temporarily missing keeps its spec and
          // the backend can still hide disabled-plugin routes.
          pluginSpec: providerById.has(target.providerId)
            ? (providerById.get(target.providerId)?.spec || undefined)
            : (target.pluginSpec || undefined),
          providerId: target.providerId,
          targetModel: target.targetModel.trim(),
          priority: target.priority,
          weight: target.weight,
          enabled: target.enabled,
          when: targetWhenFromDraft(target.when),
        })),
      });
      message.success(t('plugins.routes.associations.saveSuccess'));
      onSaved(saved);
    } catch (error) {
      setFormError(
        t('plugins.routes.associations.saveFailed', { error: formatPluginError(error) }),
      );
    } finally {
      setSaving(false);
    }
  };

  const developer = route ? resolveModelRouteDeveloper(route, providerNameById) : 'other';
  const brandName = isBuiltinModelRouteDeveloper(developer)
    ? MODEL_DEVELOPER_BRAND[developer]
    : developer;

  return (
    <Modal
      open={open && Boolean(route)}
      title={route
        ? t('plugins.routes.associations.title', { modelId: route.modelId })
        : ''}
      width="min(1180px, 94vw)"
      footer={null}
      onCancel={saving ? undefined : onClose}
      mask={{ closable: !saving }}
      rootClassName={`${styles.modalRoot} ${styles.associationsModalRoot}`}
    >
      <div className={`${modalStyles.content} ${styles.associationsContent}`}>
        <div className={styles.associationsLayout}>
          <div className={styles.associationsMain}>
            {route ? (
          <div className={styles.routeSummary}>
            <PluginIcon icon="" name={brandName} size={30} monochrome />
            <div className={styles.routeSummaryText}>
              <span className={styles.routeSummaryName}>
                {route.displayName || route.modelId}
              </span>
              <span className={styles.routeSummaryMeta}>
                <code className={styles.routeSummaryModelId}>{route.modelId}</code>
                <span className={styles.developerPill}>
                  {modelRouteDeveloperLabel(developer, t)}
                </span>
              </span>
            </div>
          </div>
        ) : null}

        <div className={modalStyles.sectionCard}>
          <h3 className={modalStyles.sectionTitle}>
            {t('plugins.routes.associations.policyTitle')}
          </h3>
          <div className={styles.policyGrid}>
            <div className={styles.policyField}>
              <span className={modalStyles.formLabel}>
                {t('plugins.routes.editor.strategy')}
                <FieldHelp text={t('plugins.routes.editor.strategyHelp')} />
              </span>
              <Select<ModelRouteLoadBalancerStrategy>
                className={styles.selectFull}
                value={strategy}
                options={strategyOptions}
                onChange={setStrategy}
              />
            </div>
            <div className={styles.policyField}>
              <span className={modalStyles.formLabel}>
                {t('plugins.routes.editor.sticky')}
                <FieldHelp text={t('plugins.routes.editor.stickyHelp')} />
              </span>
              <Select<ModelRouteStickyMode>
                className={styles.selectFull}
                popupMatchSelectWidth={false}
                value={stickyMode}
                options={stickyOptions}
                onChange={setStickyMode}
              />
            </div>
          </div>
        </div>

        <div className={modalStyles.sectionCard}>
          <h3 className={modalStyles.sectionTitle}>
            {t('plugins.routes.editor.targetsTitle')}
          </h3>
          <p className={modalStyles.sectionHint}>{t('plugins.routes.editor.targetsHint')}</p>

          {showEmptyRulesHint ? (
            <div className={styles.inlineWarning} role="status">
              <TriangleAlert size={13} aria-hidden="true" />
              <span>{t('plugins.routes.associations.emptyRulesHint')}</span>
            </div>
          ) : null}

          {showAllDisabledHint ? (
            <div className={styles.inlineWarning} role="status">
              <TriangleAlert size={13} aria-hidden="true" />
              <span>{t('plugins.routes.editor.allRulesDisabledHint')}</span>
            </div>
          ) : null}

          {showAllChannelsUnavailableHint ? (
            <div className={styles.inlineWarning} role="status">
              <TriangleAlert size={13} aria-hidden="true" />
              <span>{t('plugins.routes.associations.allChannelsUnavailableHint')}</span>
            </div>
          ) : null}

          {targets.length === 0 ? (
            <div className={modalStyles.inlineEmpty}>
              {t('plugins.routes.associations.noRules')}
            </div>
          ) : (
            <div className={styles.targetTableScroller}>
              <div className={styles.targetTableInner}>
                <div className={styles.targetHeader}>
                  <span className={styles.targetLabel}>
                    {t('plugins.routes.editor.targetChannel')}
                  </span>
                  <span className={styles.targetLabel}>
                    {t('plugins.routes.editor.targetModel')}
                  </span>
                  <span className={styles.targetLabel}>
                    {t('plugins.routes.editor.priority')}
                  </span>
                  <span className={styles.targetLabel}>
                    {t('plugins.routes.editor.weight')}
                  </span>
                  <span className={`${styles.targetLabel} ${styles.targetLabelCenter}`}>
                    {t('plugins.routes.conditions.label')}
                  </span>
                  <span className={`${styles.targetLabel} ${styles.targetLabelCenter}`}>
                    {t('plugins.routes.editor.ruleEnabled')}
                  </span>
                  <span className={styles.targetLabel}>
                    {t('plugins.routes.editor.deleteColumn')}
                  </span>
                </div>

              {targets.map((target) => {
                const provider = providerById.get(target.providerId);
                const rowProviderOptions = target.providerId && !availableProviderIds.has(target.providerId)
                  ? [
                    ...baseProviderOptions,
                    {
                      value: target.providerId,
                      label: provider?.name || target.providerId,
                    },
                  ]
                  : baseProviderOptions;
                const providerModels = provider?.models ?? [];
                const modelOptions = providerModels.map((model) => ({
                  value: model.id,
                  label: model.name && model.name !== model.id
                    ? `${model.name} · ${model.id}`
                    : model.id,
                }));
                const modelInputValue = resolveModelRouteTargetModelInputValue(
                  target.targetModel,
                  providerModels,
                );
                const savedWhen = targetWhenFromDraft(target.when);
                const conditionSummary = formatModelRouteConditionSummary(
                  savedWhen?.condition,
                  t,
                );
                const conditionCount = target.when.nested
                  ? countModelRouteConditions(target.when.original)
                  : target.when.conditions.length;
                const hasProviderId = target.providerId.trim().length > 0;
                const channelStatus = resolveChannelStatus(target.providerId);
                const targetStatus = resolveModelRouteTargetStatus(target, channelAvailability);
                // Missing while the opener is refreshing is provisional; do
                // not flash a "channel removed" warning during a reload.
                const providerLoading = hasProviderId && !provider && providersReloading;
                const channelUnavailable = target.enabled
                  && hasProviderId
                  && !providerLoading
                  && channelStatus !== 'available';
                const targetUnavailable = target.enabled
                  && hasProviderId
                  && !providerLoading
                  && !(providersReloading && targetStatus === 'model_missing')
                  && targetStatus !== 'available';
                const isConditionPanelOpen = expandedConditionKeys.has(target.key);
                const conditionButtonClassName = target.when.enabled
                  ? `${styles.conditionButton} ${styles.conditionButtonActive}`
                  : conditionCount > 0
                    ? `${styles.conditionButton} ${styles.conditionButtonDraft}`
                    : `${styles.conditionButton}${
                      isConditionPanelOpen ? ` ${styles.conditionButtonOpen}` : ''
                    }`;
                return (
                  <div key={target.key} className={styles.targetItem}>
                    <div
                      className={`${styles.targetRow} ${
                        target.enabled ? '' : styles.targetRowDisabled
                      }`}
                    >
                    <Select<string>
                      showSearch={{
                        filterOption: (inputValue, option) => {
                          const needle = inputValue.trim().toLowerCase();
                          if (!needle) {
                            return true;
                          }
                          const optionProvider = providerById.get(String(option?.value ?? ''));
                          if (!optionProvider) {
                            return String(option?.label ?? '').toLowerCase().includes(needle);
                          }
                          return [
                            optionProvider.name,
                            optionProvider.id,
                            ...normalizeChannelTags(optionProvider.tags),
                          ].join(' ').toLowerCase().includes(needle);
                        },
                      }}
                      loading={providersReloading}
                      status={channelUnavailable ? 'warning' : undefined}
                      value={target.providerId || undefined}
                      options={rowProviderOptions}
                      placeholder={t('plugins.routes.editor.channelPlaceholder')}
                      style={{ width: '100%' }}
                      onChange={(value) => updateTarget(target.key, { providerId: value })}
                      optionRender={(option) => {
                        const optionProvider = providerById.get(String(option.value));
                        if (!optionProvider) {
                          return (
                            <span className={styles.providerOption}>
                              <span className={styles.providerOptionText}>
                                <span className={styles.providerOptionName}>
                                  {String(option.value)}
                                </span>
                                <span className={styles.providerOptionWarning}>
                                  {t('plugins.routes.editor.missingChannel', {
                                    providerId: String(option.value),
                                  })}
                                </span>
                              </span>
                            </span>
                          );
                        }
                        const optionStatus = resolveChannelStatus(optionProvider.id);
                        const optionMeta = isCustomChannelProvider(optionProvider)
                          ? (
                            <span className={optionStatus === 'channel_disabled'
                              ? styles.providerOptionWarning
                              : styles.providerOptionMeta}
                            >
                              {optionStatus === 'channel_disabled'
                                ? t('plugins.routes.editor.customChannelDisabled')
                                : t('plugins.routes.editor.customChannelEnabled')}
                            </span>
                          )
                          : (channelAvailability.enabledAccountCountByProvider[
                            optionProvider.id
                          ] ?? 0) === 0
                            ? (
                              <span className={styles.providerOptionWarning}>
                                {t('plugins.routes.editor.noEnabledAccounts')}
                              </span>
                            )
                            : (
                              <span className={styles.providerOptionMeta}>
                                {t('plugins.routes.editor.accountCount', {
                                  count: channelAvailability.enabledAccountCountByProvider[
                                    optionProvider.id
                                  ] ?? 0,
                                })}
                              </span>
                            );
                        return (
                          <span className={styles.providerOption}>
                            <PluginIcon
                              icon={optionProvider.icon}
                              name={optionProvider.name || optionProvider.id}
                              size={20}
                              monochrome
                            />
                            <span className={styles.providerOptionText}>
                              <span className={styles.providerOptionName}>
                                {optionProvider.name || optionProvider.id}
                              </span>
                              {optionMeta}
                            </span>
                          </span>
                        );
                      }}
                    />
                    <div className={styles.targetModelCell}>
                      <ImeSafeAutoComplete
                        allowClear
                        status={targetUnavailable && targetStatus === 'model_missing' ? 'warning' : undefined}
                        value={modelInputValue}
                        options={modelOptions}
                        placeholder={t('plugins.routes.editor.modelPlaceholder')}
                        style={{ width: '100%' }}
                        onChange={(value) => updateTarget(
                          target.key,
                          {
                            targetModel: resolveModelRouteTargetModelIdFromInput(
                              value ?? '',
                              providerModels,
                            ),
                          },
                        )}
                        filterOption={(inputValue, option) => {
                          const label = String(option?.label ?? '').toLowerCase();
                          const value = String(option?.value ?? '').toLowerCase();
                          const needle = inputValue.toLowerCase();
                          return label.includes(needle) || value.includes(needle);
                        }}
                      />
                    </div>
                    <InputNumber
                      className={styles.numberInput}
                      min={0}
                      precision={0}
                      value={target.priority}
                      aria-label={t('plugins.routes.editor.priority')}
                      onChange={(value) => updateTarget(target.key, {
                        priority: typeof value === 'number' ? value : 0,
                      })}
                      onBlur={scheduleReorderTargets}
                      onPressEnter={reorderTargets}
                    />
                    <InputNumber
                      className={styles.numberInput}
                      min={1}
                      max={1000}
                      precision={0}
                      value={target.weight}
                      aria-label={t('plugins.routes.editor.weight')}
                      onChange={(value) => updateTarget(target.key, {
                        weight: typeof value === 'number' ? value : 1,
                      })}
                      onBlur={scheduleReorderTargets}
                      onPressEnter={reorderTargets}
                    />
                    <div className={styles.targetConditionCell}>
                      <Tooltip
                        title={conditionSummary || t('plugins.routes.conditions.configure')}
                      >
                        <button
                          type="button"
                          className={conditionButtonClassName}
                          aria-label={t('plugins.routes.conditions.label')}
                          aria-expanded={isConditionPanelOpen}
                          aria-controls={isConditionPanelOpen
                            ? `condition-panel-${target.key}`
                            : undefined}
                          onClick={() => toggleConditionPanel(target.key)}
                        >
                          <Filter size={13} aria-hidden="true" />
                          {conditionCount > 0 ? <span>{conditionCount}</span> : null}
                        </button>
                      </Tooltip>
                    </div>
                    <div className={styles.targetSwitchCell}>
                      <Switch
                        size="small"
                        checked={target.enabled}
                        aria-label={t('plugins.routes.editor.ruleEnabled')}
                        onChange={(checked) => updateTarget(target.key, { enabled: checked })}
                      />
                    </div>
                    <Tooltip title={t('plugins.routes.editor.removeRule')}>
                      <span className={styles.iconTooltipHost}>
                        <button
                          type="button"
                          className={modalStyles.iconButton}
                          aria-label={t('plugins.routes.editor.removeRule')}
                          onClick={() => handleRemoveRule(target.key)}
                        >
                          <Trash2 size={14} aria-hidden="true" />
                        </button>
                      </span>
                    </Tooltip>
                    </div>
                    {targetUnavailable ? (
                      <div className={styles.targetStatusHint} role="status">
                        <TriangleAlert size={12} aria-hidden="true" />
                        <span>
                          {targetStatus === 'model_missing'
                            ? t('plugins.routes.editor.targetModelStatusMissing')
                            : targetStatus === 'channel_disabled'
                              ? t('plugins.routes.editor.channelStatusDisabled')
                              : targetStatus === 'missing'
                                ? t('plugins.routes.editor.channelStatusMissing')
                                : t('plugins.routes.editor.channelStatusNoAccounts')}
                        </span>
                      </div>
                    ) : null}
                    {isConditionPanelOpen ? (
                      <TargetConditionPanel
                        id={`condition-panel-${target.key}`}
                        when={target.when}
                        error={conditionErrors[target.key]}
                        onChange={(update) => patchTargetWhen(target.key, update)}
                      />
                    ) : null}
                  </div>
                );
              })}
              </div>
            </div>
          )}

          <button
            type="button"
            className={`${modalStyles.actionButton} ${styles.addRuleButton}`}
            onClick={handleAddRule}
          >
            <Plus size={14} aria-hidden="true" />
            <span>{t('plugins.routes.editor.addRule')}</span>
          </button>
        </div>

          </div>

          <aside className={styles.associationsPreviewPane}>
            <div className={styles.previewPaneHeader}>
              <h3 className={modalStyles.sectionTitle}>
                {t('plugins.routes.editor.previewTitle')}
              </h3>
              <p className={modalStyles.sectionHint}>
                {t('plugins.routes.editor.previewHint')}
              </p>
            </div>

            <div className={styles.previewFilterRow}>
              <Input
                allowClear
                size="small"
                value={previewFilter}
                onChange={(event) => setPreviewFilter(event.target.value)}
                prefix={<Search size={13} aria-hidden="true" />}
                placeholder={t('plugins.routes.associations.previewFilterPlaceholder')}
              />
            </div>

            {previewGroups.length === 0 ? (
              <div className={modalStyles.inlineEmpty}>
                {t('plugins.routes.editor.previewEmpty')}
              </div>
            ) : filteredPreviewGroups.length === 0 ? (
              <div className={modalStyles.inlineEmpty}>
                {t('plugins.routes.associations.previewFilterEmpty')}
              </div>
            ) : (
              <div className={styles.previewGroups}>
                {filteredPreviewGroups.map((group) => (
                  <div key={group.priority} className={styles.previewGroup}>
                    <div className={styles.previewGroupHeader}>
                      <span className={styles.previewPriority}>
                        {t('plugins.routes.priorityShort', { priority: group.priority })}
                      </span>
                      <span className={styles.previewGroupMeta}>
                        {t('plugins.routes.priorityMeta', { count: group.entries.length })}
                      </span>
                    </div>
                    <div className={styles.previewRows}>
                      {group.entries.map(({ target, percent }) => {
                        const provider = providerById.get(target.providerId);
                        const hasProviderId = target.providerId.trim().length > 0;
                        // A channel that is missing only because the list is
                        // still reloading is not a missing channel yet.
                        const providerLoading = hasProviderId && !provider && providersReloading;
                        const targetStatus = resolveModelRouteTargetStatus(target, channelAvailability);
                        const targetUnavailable = target.enabled
                          && hasProviderId
                          && !providerLoading
                          && !(providersReloading && targetStatus === 'model_missing')
                          && targetStatus !== 'available';
                        const protocol = inferPluginProtocolLabel(provider, target.targetModel);
                        const previewModelText = resolveModelRouteTargetModelInputValue(
                          target.targetModel,
                          provider?.models ?? [],
                        );
                        const savedWhen = targetWhenFromDraft(target.when);
                        const conditionCount = savedWhen?.enabled
                          ? countModelRouteConditions(savedWhen.condition)
                          : 0;
                        let weightClassName = styles.previewWeight;
                        let weightContent: React.ReactNode;
                        if (!target.enabled) {
                          weightContent = t('plugins.routes.rule.disabled');
                        } else if (!hasProviderId) {
                          weightContent = '—';
                        } else if (targetUnavailable) {
                          // Semantic badge instead of a misleading percentage:
                          // this rule can never be selected in its current state.
                          weightClassName = `${styles.previewWeight} ${
                            targetStatus === 'channel_disabled'
                              ? styles.previewStatusDisabled
                              : styles.previewStatusWarning
                          }`;
                          weightContent = targetStatus === 'channel_disabled'
                            ? t('plugins.routes.previewStatus.channelDisabled')
                            : targetStatus === 'missing'
                              ? t('plugins.routes.previewStatus.channelMissing')
                              : targetStatus === 'model_missing'
                                ? t('plugins.routes.previewStatus.modelMissing')
                                : t('plugins.routes.previewStatus.noEnabledAccounts');
                        } else {
                          weightContent = percent != null
                            ? `${percent}%`
                            : t('plugins.routes.rule.disabled');
                        }
                        return (
                          <div
                            key={target.key}
                            className={`${styles.previewRow} ${
                              target.enabled && !targetUnavailable
                                ? ''
                                : styles.previewRowDisabled
                            }`}
                          >
                            <span className={styles.previewChannel}>
                              {provider ? (
                                <PluginIcon
                                  icon={provider.icon}
                                  name={provider.name || provider.id}
                                  size={16}
                                  monochrome
                                />
                              ) : null}
                              <span
                                className={styles.previewChannelName}
                                title={target.providerId || undefined}
                              >
                                {provider?.name || target.providerId || '—'}
                              </span>
                            </span>
                            <span className={weightClassName}>{weightContent}</span>
                            <span className={styles.previewRouteLine}>
                              {providerLoading ? (
                                <span className={styles.previewChannelLoading}>
                                  {t('plugins.routes.associations.loadingChannel')}
                                </span>
                              ) : protocol ? (
                                <span className={styles.protocolBadge}>{protocol}</span>
                              ) : null}
                              <span className={styles.previewArrow} aria-hidden="true">→</span>
                              <code
                                className={styles.previewModel}
                                title={target.targetModel || undefined}
                              >
                                {previewModelText || '—'}
                              </code>
                              {conditionCount > 0 ? (
                                <Tooltip
                                  title={formatModelRouteConditionSummary(
                                    savedWhen?.condition,
                                    t,
                                  )}
                                >
                                  <span
                                    className={styles.previewConditionBadge}
                                    aria-label={t('plugins.routes.conditions.label')}
                                  >
                                    <Filter size={10} aria-hidden="true" />
                                    <span>{conditionCount}</span>
                                  </span>
                                </Tooltip>
                              ) : null}
                            </span>
                          </div>
                        );
                      })}
                    </div>
                  </div>
                ))}
              </div>
            )}
          </aside>
        </div>

        {formError ? <div className={modalStyles.formError}>{formError}</div> : null}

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
            disabled={saving || !route}
            onClick={() => void handleSave()}
          >
            <Save size={15} aria-hidden="true" />
            <span>
              {saving
                ? t('plugins.routes.associations.saving')
                : t('plugins.routes.associations.save')}
            </span>
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default ModelRouteAssociationsModal;
