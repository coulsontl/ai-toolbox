import React from 'react';
import { App, Input, InputNumber, Modal, Select, Switch, Tooltip } from 'antd';
import { Plus, Save, Search, Trash2, TriangleAlert } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import FieldHelp from '@/components/common/FieldHelp';
import ImeSafeAutoComplete from '@/components/common/ImeSafeAutoComplete';
import {
  upsertPluginModelRoute,
  type ModelRouteLoadBalancerStrategy,
  type ModelRouteStickyMode,
  type PluginModelRouteRecord,
  type PluginProviderRow,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import {
  computePriorityWeightPreview,
  filterModelRoutePreviewGroups,
  inferPluginProtocolLabel,
  isBuiltinModelRouteDeveloper,
  MODEL_DEVELOPER_BRAND,
  modelRouteDeveloperLabel,
  resolveModelRouteDeveloper,
} from '../utils/modelRouteHelpers';
import PluginIcon from './PluginIcon';
import modalStyles from './PluginModals.module.less';
import styles from './ModelRouterModals.module.less';

interface DraftTarget {
  /** Stable React key; never written to the backend. */
  key: string;
  id: string | null;
  providerId: string;
  targetModel: string;
  priority: number;
  weight: number;
  enabled: boolean;
}

interface ModelRouteAssociationsModalProps {
  open: boolean;
  /** The route whose upstream channel chain is edited. */
  route: PluginModelRouteRecord | null;
  providers: PluginProviderRow[];
  /** True while the opener refreshes channels; the picker shows progress. */
  providersReloading?: boolean;
  /** Signed-in account counts, keyed by plugin provider id. */
  accountCounts: Record<string, number>;
  onClose: () => void;
  onSaved: (route: PluginModelRouteRecord) => void;
}

const ModelRouteAssociationsModal: React.FC<ModelRouteAssociationsModalProps> = ({
  open,
  route,
  providers,
  providersReloading = false,
  accountCounts,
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
    setTargets(route.targets.map((target) => ({
      key: nextKey(),
      id: target.id,
      providerId: target.providerId,
      targetModel: target.targetModel,
      priority: target.priority,
      weight: target.weight,
      enabled: target.enabled,
    })));
    setPreviewFilter('');
    setSaving(false);
    setFormError(null);
  }, [open, route]);

  const providerById = React.useMemo(
    () => new Map(providers.map((provider) => [provider.id, provider])),
    [providers],
  );

  const providerNameById = React.useMemo(
    () => new Map(providers.map((provider) => [provider.id, provider.name || provider.id])),
    [providers],
  );

  const missingProviderIds = React.useMemo(() => {
    const ids = new Set<string>();
    for (const target of targets) {
      if (target.providerId && !providerById.has(target.providerId)) {
        ids.add(target.providerId);
      }
    }
    return [...ids];
  }, [providerById, targets]);

  const previewGroups = React.useMemo(
    () => computePriorityWeightPreview(targets),
    [targets],
  );

  const filteredPreviewGroups = React.useMemo(
    () => filterModelRoutePreviewGroups(previewGroups, previewFilter, providerNameById),
    [previewFilter, previewGroups, providerNameById],
  );

  const allRulesDisabled = targets.length > 0
    && targets.every((target) => !target.enabled);
  const showEmptyRulesHint = Boolean(route?.enabled) && targets.length === 0;
  const showAllDisabledHint = Boolean(route?.enabled) && allRulesDisabled;

  const providerOptions = React.useMemo(() => {
    const options = providers.map((provider) => ({
      value: provider.id,
      label: provider.name || provider.id,
    }));
    for (const providerId of missingProviderIds) {
      options.push({ value: providerId, label: providerId });
    }
    return options;
  }, [missingProviderIds, providers]);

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
    { value: 'disabled', label: t('plugins.routes.sticky.disabled') },
  ], [t]);

  const updateTarget = (key: string, patch: Partial<DraftTarget>) => {
    setTargets((current) => current.map((target) => (
      target.key === key ? { ...target, ...patch } : target
    )));
  };

  const handleAddRule = () => {
    setTargets((current) => [...current, {
      key: nextKey(),
      id: null,
      providerId: providers[0]?.id ?? '',
      targetModel: '',
      priority: 0,
      weight: 100,
      enabled: true,
    }]);
  };

  const handleRemoveRule = (key: string) => {
    setTargets((current) => current.filter((target) => target.key !== key));
  };

  const handleSave = async () => {
    if (!route) {
      return;
    }
    if (targets.some((target) => !target.providerId || !target.targetModel.trim())) {
      setFormError(t('plugins.routes.editor.targetIncomplete'));
      return;
    }
    if (targets.some((target) => (
      !Number.isFinite(target.weight) || target.weight < 1 || target.weight > 1000
    ))) {
      setFormError(t('plugins.routes.editor.weightRange'));
      return;
    }

    setSaving(true);
    setFormError(null);
    try {
      const saved = await upsertPluginModelRoute({
        id: route.id,
        modelId: route.modelId,
        loadBalancerStrategy: strategy,
        stickyMode,
        targets: targets.map((target) => ({
          id: target.id,
          pluginSpec: providerById.get(target.providerId)?.spec || undefined,
          providerId: target.providerId,
          targetModel: target.targetModel.trim(),
          priority: target.priority,
          weight: target.weight,
          enabled: target.enabled,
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
                  {t('plugins.routes.editor.protocol')}
                </span>
                <span className={styles.targetLabel}>
                  {t('plugins.routes.editor.priority')}
                </span>
                <span className={styles.targetLabel}>
                  {t('plugins.routes.editor.weight')}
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
                const protocol = inferPluginProtocolLabel(provider, target.targetModel);
                const modelOptions = (provider?.models ?? []).map((model) => ({
                  value: model.id,
                  label: model.name && model.name !== model.id
                    ? `${model.name} · ${model.id}`
                    : model.id,
                }));
                return (
                  <div
                    key={target.key}
                    className={`${styles.targetRow} ${
                      target.enabled ? '' : styles.targetRowDisabled
                    }`}
                  >
                    <Select<string>
                      showSearch
                      loading={providersReloading}
                      optionFilterProp="label"
                      value={target.providerId || undefined}
                      options={providerOptions}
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
                              <span className={styles.providerOptionMeta}>
                                {t('plugins.routes.editor.accountCount', {
                                  count: accountCounts[optionProvider.id] ?? 0,
                                })}
                              </span>
                            </span>
                          </span>
                        );
                      }}
                    />
                    <div className={styles.targetModelCell}>
                      <ImeSafeAutoComplete
                        allowClear
                        value={target.targetModel}
                        options={modelOptions}
                        placeholder={t('plugins.routes.editor.modelPlaceholder')}
                        style={{ width: '100%' }}
                        onChange={(value) => updateTarget(
                          target.key,
                          { targetModel: value ?? '' },
                        )}
                        filterOption={(inputValue, option) => {
                          const label = String(option?.label ?? '').toLowerCase();
                          const value = String(option?.value ?? '').toLowerCase();
                          const needle = inputValue.toLowerCase();
                          return label.includes(needle) || value.includes(needle);
                        }}
                      />
                    </div>
                    <div className={styles.targetProtocolCell}>
                      {protocol ? (
                        <span className={styles.protocolBadge}>{protocol}</span>
                      ) : (
                        <span className={styles.protocolEmpty}>—</span>
                      )}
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
                    />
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
                        const protocol = inferPluginProtocolLabel(provider, target.targetModel);
                        return (
                          <div
                            key={target.key}
                            className={`${styles.previewRow} ${
                              target.enabled ? '' : styles.previewRowDisabled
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
                            <span className={styles.previewWeight}>
                              {target.enabled && percent != null
                                ? `${percent}%`
                                : t('plugins.routes.rule.disabled')}
                            </span>
                            <span className={styles.previewRouteLine}>
                              {protocol ? (
                                <span className={styles.protocolBadge}>{protocol}</span>
                              ) : null}
                              <span className={styles.previewArrow} aria-hidden="true">→</span>
                              <code
                                className={styles.previewModel}
                                title={target.targetModel || undefined}
                              >
                                {target.targetModel || '—'}
                              </code>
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
