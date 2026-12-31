import React from 'react';
import { Button, Input, Modal, Select, Spin, Table, Tooltip, message } from '@/ui';
import type { ColumnsType, ColumnType } from '@/ui';
import { Pencil, Plus, RefreshCw, Search, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import InlineNotice from '@/components/common/InlineNotice';
import {
  computeResizableTableScrollX,
  ResizableTableHeaderCell,
  useResizableColumns,
  type ColumnWidthSpecs,
  type ResizableTableHeaderCellProps,
} from '@/components/common/TableColumnResize';
import {
  deleteModelPricing,
  fetchRemoteModelPricing,
  getGatewayPricingConfig,
  getModelPricingList,
  saveGatewayPricingConfig,
  type GatewayPricingConfig,
  type ModelPricing,
} from '@/services';
import { formatUsd } from '../utils/gatewayFormatters';
import {
  filterModelPricing,
  formatContextTierThreshold,
  resolveEffectiveTierPricing,
} from '../utils/modelPricing';
import ModelPricingEditModal from './ModelPricingEditModal';
import styles from './ModelPricingModal.module.less';

interface ModelPricingModalProps {
  open: boolean;
  onClose: () => void;
}

type PricingCliKey =
  | 'claude'
  | 'codex'
  | 'grok'
  | 'kimi'
  | 'gemini'
  | 'antigravity'
  | 'workbuddy_desktop'
  | 'codebuddy_cli';
type PricingConfigState = Record<PricingCliKey, GatewayPricingConfig>;

const pricingCliKeys: readonly PricingCliKey[] = [
  'claude',
  'codex',
  'grok',
  'kimi',
  'gemini',
  'antigravity',
  'workbuddy_desktop',
  'codebuddy_cli',
];
const costPattern = /^\d+(?:\.\d+)?$/;

type PricingColumnKey =
  | 'model_id'
  | 'display_name'
  | 'input_cost_per_million'
  | 'output_cost_per_million'
  | 'cache_read_cost_per_million'
  | 'cache_creation_cost_per_million'
  | 'actions';

const PRICING_COLUMN_WIDTHS_STORAGE_KEY = 'ai-toolbox:gateway-model-pricing:column-widths';
const PRICING_TABLE_MIN_SCROLL_X = 840;

const PRICING_COLUMN_WIDTH_SPECS: ColumnWidthSpecs<PricingColumnKey> = {
  model_id: { minWidth: 100 },
  display_name: { minWidth: 88 },
  input_cost_per_million: { minWidth: 56 },
  output_cost_per_million: { minWidth: 56 },
  cache_read_cost_per_million: { minWidth: 64 },
  cache_creation_cost_per_million: { minWidth: 64 },
  actions: { minWidth: 64 },
};

// Scroll-x estimates before any column is resized (sum 832, below the 840
// floor, so the default layout is unchanged) and the drag fallback width when
// a header cell cannot be measured.
const PRICING_COLUMN_DEFAULT_WIDTHS: Record<PricingColumnKey, number> = {
  model_id: 220,
  display_name: 180,
  input_cost_per_million: 76,
  output_cost_per_million: 76,
  cache_read_cost_per_million: 96,
  cache_creation_cost_per_million: 96,
  actions: 88,
};

const PRICING_COLUMN_SCROLL_COLUMNS: readonly { key: PricingColumnKey; defaultWidth: number }[] =
  (Object.keys(PRICING_COLUMN_DEFAULT_WIDTHS) as PricingColumnKey[]).map((key) => ({
    key,
    defaultWidth: PRICING_COLUMN_DEFAULT_WIDTHS[key],
  }));

const createDefaultPricingConfigs = (): PricingConfigState => ({
  claude: { cost_multiplier: '1.0', pricing_model_source: 'upstream' },
  codex: { cost_multiplier: '1.0', pricing_model_source: 'upstream' },
  grok: { cost_multiplier: '1.0', pricing_model_source: 'upstream' },
  kimi: { cost_multiplier: '1.0', pricing_model_source: 'upstream' },
  gemini: { cost_multiplier: '1.0', pricing_model_source: 'upstream' },
  antigravity: { cost_multiplier: '1.0', pricing_model_source: 'upstream' },
  workbuddy_desktop: { cost_multiplier: '1.0', pricing_model_source: 'upstream' },
  codebuddy_cli: { cost_multiplier: '1.0', pricing_model_source: 'upstream' },
});

const createEmptyPricing = (): ModelPricing => ({
  model_id: '',
  display_name: '',
  input_cost_per_million: '0',
  output_cost_per_million: '0',
  cache_read_cost_per_million: '0',
  cache_creation_cost_per_million: '0',
  context_tiers: [],
});

const isConfigDirty = (
  currentConfigs: PricingConfigState,
  originalConfigs: PricingConfigState | null,
) => {
  if (!originalConfigs) {
    return false;
  }
  return pricingCliKeys.some((cliKey) => {
    const currentConfig = currentConfigs[cliKey];
    const originalConfig = originalConfigs[cliKey];
    return (
      currentConfig.cost_multiplier !== originalConfig.cost_multiplier ||
      currentConfig.pricing_model_source !== originalConfig.pricing_model_source
    );
  });
};

const isNonNegativeDecimalString = (value: string) => costPattern.test(value.trim());

const formatCost = (value: string) => `$${value}`;

const ModelPricingModal: React.FC<ModelPricingModalProps> = ({ open, onClose }) => {
  const { t } = useTranslation();
  const [pricingList, setPricingList] = React.useState<ModelPricing[]>([]);
  const [pricingLoading, setPricingLoading] = React.useState(false);
  const [configLoading, setConfigLoading] = React.useState(false);
  const [savingConfig, setSavingConfig] = React.useState(false);
  const [syncingOfficialPricing, setSyncingOfficialPricing] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [pricingConfigs, setPricingConfigs] = React.useState<PricingConfigState>(
    createDefaultPricingConfigs,
  );
  const [originalPricingConfigs, setOriginalPricingConfigs] =
    React.useState<PricingConfigState | null>(null);
  const [editingPricing, setEditingPricing] = React.useState<ModelPricing | null>(null);
  const [isAddingPricing, setIsAddingPricing] = React.useState(false);
  const [pricingKeyword, setPricingKeyword] = React.useState('');
  const [pricingPage, setPricingPage] = React.useState(1);
  const { columnWidths, resizingKey, startResize, resetColumnWidth } = useResizableColumns({
    storageKey: PRICING_COLUMN_WIDTHS_STORAGE_KEY,
    specs: PRICING_COLUMN_WIDTH_SPECS,
  });
  const tableComponents = React.useMemo(
    () => ({ header: { cell: ResizableTableHeaderCell } }),
    [],
  );

  const loadPricingList = React.useCallback(async () => {
    setPricingLoading(true);
    try {
      const nextPricingList = await getModelPricingList();
      setPricingList(nextPricingList);
    } catch (loadError) {
      setError(
        t('gateway.page.pricing.loadModelFailed', {
          error: loadError instanceof Error ? loadError.message : String(loadError),
        }),
      );
    } finally {
      setPricingLoading(false);
    }
  }, [t]);

  const loadPricingConfigs = React.useCallback(async () => {
    setConfigLoading(true);
    try {
      const loadedConfigs = await Promise.all(
        pricingCliKeys.map(async (cliKey) => {
          const config = await getGatewayPricingConfig(cliKey);
          return [cliKey, config] as const;
        }),
      );
      const nextConfigs = createDefaultPricingConfigs();
      for (const [cliKey, config] of loadedConfigs) {
        nextConfigs[cliKey] = {
          cost_multiplier: config.cost_multiplier,
          pricing_model_source: config.pricing_model_source,
        };
      }
      setPricingConfigs(nextConfigs);
      setOriginalPricingConfigs(nextConfigs);
    } catch (loadError) {
      setError(
        t('gateway.page.pricing.loadConfigFailed', {
          error: loadError instanceof Error ? loadError.message : String(loadError),
        }),
      );
    } finally {
      setConfigLoading(false);
    }
  }, [t]);

  // The modal stays mounted and only toggles `open`, so the previous visit's
  // search must not leak into this one. Keyed on `open` alone: the loaders
  // below depend on `t`, and clearing the box on a language switch would wipe
  // what the user is typing.
  React.useEffect(() => {
    if (open) {
      setPricingKeyword('');
      setPricingPage(1);
    }
  }, [open]);

  React.useEffect(() => {
    if (!open) {
      return;
    }
    setError(null);
    void loadPricingConfigs();
    void loadPricingList();
  }, [loadPricingConfigs, loadPricingList, open]);

  const filteredPricingList = React.useMemo(
    () => filterModelPricing(pricingList, pricingKeyword),
    [pricingList, pricingKeyword],
  );

  const dirty = isConfigDirty(pricingConfigs, originalPricingConfigs);

  const updatePricingConfig = React.useCallback(
    (cliKey: PricingCliKey, patch: Partial<GatewayPricingConfig>) => {
      setPricingConfigs((currentConfigs) => ({
        ...currentConfigs,
        [cliKey]: {
          ...currentConfigs[cliKey],
          ...patch,
        },
      }));
    },
    [],
  );

  const handleSaveConfigs = React.useCallback(async () => {
    for (const cliKey of pricingCliKeys) {
      if (!isNonNegativeDecimalString(pricingConfigs[cliKey].cost_multiplier)) {
        message.error(
          t('gateway.page.pricing.invalidMultiplierForCli', {
            cli: t(`settings.gateway.cli.${cliKey}`),
          }),
        );
        return;
      }
    }

    setSavingConfig(true);
    try {
      const savedConfigs = createDefaultPricingConfigs();
      for (const cliKey of pricingCliKeys) {
        savedConfigs[cliKey] = await saveGatewayPricingConfig(cliKey, {
          cost_multiplier: pricingConfigs[cliKey].cost_multiplier.trim(),
          pricing_model_source: pricingConfigs[cliKey].pricing_model_source,
        });
      }
      setPricingConfigs(savedConfigs);
      setOriginalPricingConfigs(savedConfigs);
      message.success(t('gateway.page.pricing.configSaved'));
    } catch (saveError) {
      message.error(
        t('gateway.page.pricing.saveConfigFailed', {
          error: saveError instanceof Error ? saveError.message : String(saveError),
        }),
      );
    } finally {
      setSavingConfig(false);
    }
  }, [pricingConfigs, t]);

  const handleAddPricing = React.useCallback(() => {
    setIsAddingPricing(true);
    setEditingPricing(createEmptyPricing());
  }, []);

  const handleSyncOfficialPricing = React.useCallback(async () => {
    setSyncingOfficialPricing(true);
    try {
      const result = await fetchRemoteModelPricing();
      // `attempts` lists every source the backend tried in order, so more than
      // one entry means the primary source failed and a mirror answered.
      if (result.attempts.length > 1) {
        message.info(
          t('gateway.page.pricing.officialSyncFromMirror', {
            count: result.inserted_count,
          }),
        );
      } else {
        message.success(
          t('gateway.page.pricing.officialSyncSucceeded', {
            count: result.inserted_count,
          }),
        );
      }
      await loadPricingList();
    } catch (syncError) {
      message.error(
        t('gateway.page.pricing.officialSyncFailed', {
          error: syncError instanceof Error ? syncError.message : String(syncError),
        }),
      );
    } finally {
      setSyncingOfficialPricing(false);
    }
  }, [loadPricingList, t]);

  const handleEditPricing = React.useCallback((pricing: ModelPricing) => {
    setIsAddingPricing(false);
    setEditingPricing(pricing);
  }, []);

  const handleDeletePricing = React.useCallback(
    (pricing: ModelPricing) => {
      Modal.confirm({
        title: t('gateway.page.pricing.deleteConfirmTitle'),
        content: t('gateway.page.pricing.deleteConfirmDesc', { modelId: pricing.model_id }),
        okText: t('common.delete'),
        cancelText: t('common.cancel'),
        okButtonProps: { danger: true },
        onOk: async () => {
          await deleteModelPricing(pricing.model_id);
          message.success(t('gateway.page.pricing.pricingDeleted'));
          await loadPricingList();
        },
      });
    },
    [loadPricingList, t],
  );

  const handlePricingSaved = React.useCallback(() => {
    void loadPricingList();
  }, [loadPricingList]);

  const resizablePricingColumnProps = (
    columnKey: PricingColumnKey,
  ): Pick<ColumnType<ModelPricing>, 'width' | 'onHeaderCell'> => ({
    width: columnWidths[columnKey] ?? PRICING_COLUMN_DEFAULT_WIDTHS[columnKey],
    onHeaderCell: () => ({
      resizable: true,
      resizing: resizingKey === columnKey,
      onResizeStart: (event: React.PointerEvent<HTMLSpanElement>) =>
        startResize(columnKey, event, PRICING_COLUMN_DEFAULT_WIDTHS[columnKey]),
      onResizeReset: () => resetColumnWidth(columnKey),
    } as ResizableTableHeaderCellProps),
  });

  const pricingScrollX = computeResizableTableScrollX(
    PRICING_COLUMN_SCROLL_COLUMNS,
    columnWidths,
    PRICING_COLUMN_WIDTH_SPECS,
    PRICING_TABLE_MIN_SCROLL_X,
  );

  const pricingColumns: ColumnsType<ModelPricing> = [
    {
      title: t('gateway.page.pricing.modelId'),
      dataIndex: 'model_id',
      ...resizablePricingColumnProps('model_id'),
      render: (value: string, record) => {
        const contextTiers = [...(record.context_tiers ?? [])].sort(
          (leftTier, rightTier) => leftTier.over_tokens - rightTier.over_tokens,
        );
        return (
          <div className={styles.modelCell}>
            <span className={styles.monoCell}>{value}</span>
            {contextTiers.length > 0 ? (
              <Tooltip
                title={
                  <div className={styles.tierTooltip}>
                    {contextTiers.map((tier) => {
                      const effectivePricing = resolveEffectiveTierPricing(record, tier);
                      return (
                        <div key={tier.over_tokens} className={styles.tierTooltipRow}>
                          <strong>{formatContextTierThreshold(tier.over_tokens)}</strong>
                          <span>
                            {t('gateway.page.pricing.tierTooltipPrices', {
                              input: formatUsd(effectivePricing.input.value, 4),
                              output: formatUsd(effectivePricing.output.value, 4),
                              cacheRead: formatUsd(effectivePricing.cacheRead.value, 4),
                              cacheCreation: formatUsd(effectivePricing.cacheCreation.value, 4),
                            })}
                          </span>
                        </div>
                      );
                    })}
                  </div>
                }
              >
                <span className={styles.tierBadge}>
                  {formatContextTierThreshold(contextTiers[0].over_tokens)}
                  {contextTiers.length > 1 ? ` +${contextTiers.length - 1}` : ''}
                </span>
              </Tooltip>
            ) : null}
          </div>
        );
      },
    },
    {
      title: t('gateway.page.pricing.displayName'),
      dataIndex: 'display_name',
      ...resizablePricingColumnProps('display_name'),
    },
    {
      title: t('gateway.page.pricing.tableInput'),
      dataIndex: 'input_cost_per_million',
      ...resizablePricingColumnProps('input_cost_per_million'),
      align: 'right',
      render: formatCost,
    },
    {
      title: t('gateway.page.pricing.tableOutput'),
      dataIndex: 'output_cost_per_million',
      ...resizablePricingColumnProps('output_cost_per_million'),
      align: 'right',
      render: formatCost,
    },
    {
      title: t('gateway.page.pricing.tableCacheRead'),
      dataIndex: 'cache_read_cost_per_million',
      ...resizablePricingColumnProps('cache_read_cost_per_million'),
      align: 'right',
      render: formatCost,
    },
    {
      title: t('gateway.page.pricing.tableCacheCreation'),
      dataIndex: 'cache_creation_cost_per_million',
      ...resizablePricingColumnProps('cache_creation_cost_per_million'),
      align: 'right',
      render: formatCost,
    },
    {
      title: t('gateway.page.pricing.actions'),
      key: 'actions',
      ...resizablePricingColumnProps('actions'),
      align: 'right',
      render: (_, record) => (
        <div className={styles.rowActions}>
          <Button
            type="text"
            size="small"
            icon={<Pencil size={14} />}
            aria-label={t('common.edit')}
            title={t('common.edit')}
            onClick={() => handleEditPricing(record)}
          />
          <Button
            type="text"
            size="small"
            danger
            icon={<Trash2 size={14} />}
            aria-label={t('common.delete')}
            title={t('common.delete')}
            onClick={() => handleDeletePricing(record)}
          />
        </div>
      ),
    },
  ];

  return (
    <Modal
      open={open}
      title={t('gateway.page.pricing.title')}
      width={980}
      className={styles.modal}
      footer={null}
      onCancel={onClose}
    >
      <div className={styles.content}>
        {error ? <InlineNotice type="error" title={error} /> : null}

        <section className={styles.sectionCard}>
          <div className={styles.sectionHeader}>
            <h3>{t('gateway.page.pricing.defaultsTitle')}</h3>
            <Button
              type="primary"
              size="small"
              loading={savingConfig}
              disabled={configLoading || savingConfig || !dirty}
              onClick={() => void handleSaveConfigs()}
            >
              {t('common.save')}
            </Button>
          </div>

          {configLoading ? (
            <div className={styles.loadingBlock}>
              <Spin size="small" />
            </div>
          ) : (
            <div className={styles.defaultsTableWrap}>
              <table className={styles.defaultsTable}>
                <thead>
                  <tr>
                    <th>{t('gateway.page.pricing.cli')}</th>
                    <th>{t('gateway.page.pricing.costMultiplier')}</th>
                    <th>{t('gateway.page.pricing.pricingModelSource')}</th>
                  </tr>
                </thead>
                <tbody>
                  {pricingCliKeys.map((cliKey) => (
                    <tr key={cliKey}>
                      <td>{t(`settings.gateway.cli.${cliKey}`)}</td>
                      <td>
                        <Input
                          size="small"
                          inputMode="decimal"
                          className={styles.multiplierInput}
                          value={pricingConfigs[cliKey].cost_multiplier}
                          onChange={(event) =>
                            updatePricingConfig(cliKey, {
                              cost_multiplier: event.target.value,
                            })
                          }
                        />
                      </td>
                      <td>
                        <Select
                          size="small"
                          className={styles.sourceSelect}
                          value={pricingConfigs[cliKey].pricing_model_source}
                          options={[
                            {
                              value: 'upstream',
                              label: t('gateway.page.pricing.sourceUpstream'),
                            },
                            {
                              value: 'requested',
                              label: t('gateway.page.pricing.sourceRequested'),
                            },
                          ]}
                          onChange={(value) =>
                            updatePricingConfig(cliKey, {
                              pricing_model_source: value,
                            })
                          }
                        />
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </section>

        <section className={styles.listSection}>
          <div className={styles.sectionHeader}>
            <h3>
              {t('gateway.page.pricing.modelPricingDesc')}{' '}
              <span>{t('gateway.page.pricing.perMillion')}</span>
            </h3>
            <div className={styles.headerActions}>
              <Input
                size="small"
                allowClear
                className={styles.searchInput}
                value={pricingKeyword}
                placeholder={t('gateway.page.pricing.searchPlaceholder')}
                aria-label={t('gateway.page.pricing.searchPlaceholder')}
                prefix={<Search size={14} aria-hidden="true" />}
                onChange={(event) => {
                  // The list is already local, so the keyword filters as the
                  // user types; a new result set always starts at page one.
                  setPricingKeyword(event.target.value);
                  setPricingPage(1);
                }}
              />
              <Button
                size="small"
                icon={<RefreshCw size={14} />}
                loading={syncingOfficialPricing}
                disabled={syncingOfficialPricing}
                onClick={() => void handleSyncOfficialPricing()}
              >
                {t('gateway.page.pricing.syncOfficial')}
              </Button>
              <Button
                type="primary"
                size="small"
                icon={<Plus size={14} />}
                onClick={handleAddPricing}
              >
                {t('common.add')}
              </Button>
            </div>
          </div>
          <Table
            rowKey="model_id"
            size="small"
            tableLayout="fixed"
            components={tableComponents}
            columns={pricingColumns}
            dataSource={filteredPricingList}
            loading={pricingLoading}
            pagination={{
              current: pricingPage,
              defaultPageSize: 10,
              size: 'small',
              onChange: (page) => setPricingPage(page),
            }}
            locale={
              pricingKeyword.trim()
                ? { emptyText: t('gateway.page.pricing.noSearchResults') }
                : undefined
            }
            scroll={{ x: pricingScrollX }}
          />
        </section>
      </div>

      <ModelPricingEditModal
        open={Boolean(editingPricing)}
        pricing={editingPricing}
        isNew={isAddingPricing}
        onClose={() => {
          setEditingPricing(null);
          setIsAddingPricing(false);
        }}
        onSaved={handlePricingSaved}
      />
    </Modal>
  );
};

export default ModelPricingModal;
