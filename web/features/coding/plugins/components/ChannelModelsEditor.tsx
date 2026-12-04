import React from 'react';
import { App, Checkbox, Input, Tooltip } from 'antd';
import {
  CheckCircle2,
  CircleAlert,
  CircleHelp,
  CloudDownload,
  ListPlus,
  Plus,
  RefreshCw,
  Search,
  Sparkles,
  Trash2,
  Wand2,
  X,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  syncCustomChannelModels,
  testCustomChannelModel,
  type CustomChannelModel,
  type CustomChannelProtocol,
} from '@/services';
import {
  getPresetModelsVersion,
  PRESET_MODELS,
  subscribePresetModels,
} from '@/constants/presetModels';
import {
  collectPresetModelsForProtocol,
  customChannelModelAliasLabel,
  filterCustomChannelModels,
  mergeCustomChannelModels,
  normalizeCustomChannelModel,
  parseCustomChannelModelIds,
  type CustomChannelAutoSyncPatch,
} from '../utils/customChannelHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import styles from './CustomChannelModals.module.less';

/**
 * `inline` embeds the model rows in the channel form: one flat row under the
 * Key strategy field, with model IDs only. `detailed` is the standalone model
 * manager: it also exposes the upstream alias editor and per-model test.
 */
type ChannelModelsEditorMode = 'inline' | 'detailed';

interface ChannelModelsEditorProps {
  mode?: ChannelModelsEditorMode;
  /** Existing channel id; lets fetch/test reuse the stored API key. */
  channelId?: string;
  protocol: CustomChannelProtocol;
  baseUrl: string;
  /** Freshly typed key; empty on edit means "keep the stored key". */
  apiKey: string;
  models: CustomChannelModel[];
  onChange: (models: CustomChannelModel[]) => void;
  /** Persisted auto-sync switch; the section hides without a change handler. */
  autoSyncModels?: boolean;
  autoSyncModelPattern?: string;
  onAutoSyncChange?: (patch: CustomChannelAutoSyncPatch) => void;
  /** Whether the right-hand fetched-model panel is currently expanded. */
  fetchDrawerOpen: boolean;
  /** Opens and fetches, or collapses when the panel is already open. */
  onRequestFetch: () => void;
}

interface ModelTestState {
  status: 'testing' | 'success' | 'error';
  latencyMs?: number;
  error?: string;
}

type InlinePanel = 'preset' | 'batch' | null;

/** Compact capsule limit before the “more” toggle takes over. */
const MODEL_CHIP_LIMIT = 8;

const ChannelModelsEditor: React.FC<ChannelModelsEditorProps> = ({
  mode = 'inline',
  channelId,
  protocol,
  baseUrl,
  apiKey,
  models,
  onChange,
  autoSyncModels,
  autoSyncModelPattern,
  onAutoSyncChange,
  fetchDrawerOpen,
  onRequestFetch,
}) => {
  const { t } = useTranslation();
  const { message, modal } = App.useApp();
  const { TextArea } = Input;

  const presetVersion = React.useSyncExternalStore(
    subscribePresetModels,
    getPresetModelsVersion,
  );

  const [openPanel, setOpenPanel] = React.useState<InlinePanel>(null);
  const [manualModelId, setManualModelId] = React.useState('');
  const [manualApiId, setManualApiId] = React.useState('');
  const [batchText, setBatchText] = React.useState('');
  const [modelSearch, setModelSearch] = React.useState('');
  const [manualError, setManualError] = React.useState<string | null>(null);
  const [showAllChips, setShowAllChips] = React.useState(false);
  const [syncing, setSyncing] = React.useState(false);

  const [presetSearch, setPresetSearch] = React.useState('');
  const [presetSelection, setPresetSelection] = React.useState<Set<string>>(() => new Set());

  const [testStates, setTestStates] = React.useState<Record<string, ModelTestState>>({});

  const existingIds = React.useMemo(
    () => new Set(models.map((model) => model.id)),
    [models],
  );

  const presetModels = React.useMemo(
    () => collectPresetModelsForProtocol(PRESET_MODELS, protocol),
    // The preset object is mutable; the version is the re-render signal.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [presetVersion, protocol],
  );

  const credentials = React.useMemo(() => ({
    id: channelId,
    baseUrl: baseUrl.trim() || undefined,
    protocol,
    apiKey: apiKey.trim() || undefined,
  }), [apiKey, baseUrl, channelId, protocol]);

  const canUseUpstream = Boolean(baseUrl.trim()) && Boolean(channelId || apiKey.trim());

  const filteredAddedModels = React.useMemo(
    () => filterCustomChannelModels(models, modelSearch),
    [modelSearch, models],
  );

  const filteredPresets = React.useMemo(() => {
    const needle = presetSearch.trim().toLowerCase();
    if (!needle) {
      return presetModels;
    }
    return presetModels.filter((preset) =>
      `${preset.id} ${preset.name}`.toLowerCase().includes(needle));
  }, [presetModels, presetSearch]);

  const applyModels = (nextModels: CustomChannelModel[]) => {
    setManualError(null);
    onChange(nextModels);
  };

  const handleAddManual = () => {
    const id = manualModelId.trim();
    if (!id) {
      return;
    }
    if (existingIds.has(id)) {
      setManualError(t('plugins.accounts.custom.modelsEditor.duplicateModel', { model: id }));
      return;
    }
    applyModels(mergeCustomChannelModels(models, [{
      id,
      name: id,
      apiId: manualApiId,
    }]));
    setManualModelId('');
    setManualApiId('');
  };

  const handleAddBatch = () => {
    const ids = parseCustomChannelModelIds(batchText);
    if (ids.length === 0) {
      return;
    }
    const additions = ids.map((id) => ({ id, name: id, apiId: id }));
    const nextModels = mergeCustomChannelModels(models, additions);
    const addedCount = nextModels.length - models.length;
    applyModels(nextModels);
    setBatchText('');
    setOpenPanel(null);
    message.success(t('plugins.accounts.custom.modelsEditor.batchAdded', { count: addedCount }));
  };

  const handleAddPresets = () => {
    const additions = presetModels
      .filter((preset) => presetSelection.has(preset.id))
      .map((preset) => normalizeCustomChannelModel({
        id: preset.id,
        name: preset.name?.trim() || preset.id,
        apiId: preset.id,
      }));
    if (additions.length === 0) {
      return;
    }
    applyModels(mergeCustomChannelModels(models, additions));
    setPresetSelection(new Set());
    setOpenPanel(null);
    message.success(t('plugins.accounts.custom.modelsEditor.presetAdded', {
      count: additions.length,
    }));
  };

  const handleSyncNow = async () => {
    if (!canUseUpstream || syncing) {
      return;
    }
    setSyncing(true);
    try {
      const result = await syncCustomChannelModels({
        id: channelId,
        protocol,
        baseUrl: baseUrl.trim() || undefined,
        apiKey: apiKey.trim() || undefined,
        pattern: autoSyncModelPattern?.trim() ?? '',
        existingModels: models,
        persist: false,
      });
      applyModels(result.models);
      message.success(t('plugins.accounts.custom.modelsEditor.syncSuccess', {
        fetched: result.fetchedCount,
        matched: result.matchedCount,
        added: result.addedCount,
      }));
    } catch (error) {
      message.error(t('plugins.accounts.custom.modelsEditor.syncFailed', {
        error: formatPluginError(error),
      }));
    } finally {
      setSyncing(false);
    }
  };

  const handleTestModel = async (model: CustomChannelModel) => {
    setTestStates((current) => ({
      ...current,
      [model.id]: { status: 'testing' },
    }));
    try {
      const result = await testCustomChannelModel({
        ...credentials,
        modelId: model.id,
        apiId: model.apiId || model.id,
      });
      setTestStates((current) => ({
        ...current,
        [model.id]: result.success
          ? { status: 'success', latencyMs: result.latencyMs }
          : { status: 'error', error: result.error || t('plugins.accounts.custom.modelsEditor.testFailed') },
      }));
    } catch (error) {
      setTestStates((current) => ({
        ...current,
        [model.id]: { status: 'error', error: formatPluginError(error) },
      }));
    }
  };

  const handleRemoveModel = (modelId: string) => {
    applyModels(models.filter((model) => model.id !== modelId));
    setTestStates((current) => {
      const next = { ...current };
      delete next[modelId];
      return next;
    });
  };

  const handleClearModels = () => {
    if (models.length === 0) {
      return;
    }
    modal.confirm({
      title: t('plugins.accounts.custom.modelsEditor.clearConfirmTitle'),
      content: t('plugins.accounts.custom.modelsEditor.clearConfirmContent', {
        count: models.length,
      }),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: () => {
        applyModels([]);
        setTestStates({});
      },
    });
  };

  const updateApiId = (modelId: string, apiId: string) => {
    applyModels(models.map((model) => (
      model.id === modelId ? { ...model, apiId } : model
    )));
  };

  const togglePresetSelection = (modelId: string, checked: boolean) => {
    setPresetSelection((current) => {
      const next = new Set(current);
      if (checked) {
        next.add(modelId);
      } else {
        next.delete(modelId);
      }
      return next;
    });
  };

  const selectablePresetIds = filteredPresets
    .filter((preset) => !existingIds.has(preset.id))
    .map((preset) => preset.id);
  const allPresetsSelected = selectablePresetIds.length > 0
    && selectablePresetIds.every((id) => presetSelection.has(id));
  const somePresetsSelected = selectablePresetIds.some((id) => presetSelection.has(id))
    && !allPresetsSelected;

  const toggleAllPresets = (checked: boolean) => {
    setPresetSelection((current) => {
      const next = new Set(current);
      for (const id of selectablePresetIds) {
        if (checked) {
          next.add(id);
        } else {
          next.delete(id);
        }
      }
      return next;
    });
  };

  const batchParsedCount = parseCustomChannelModelIds(batchText).length;
  const visibleChipModels = showAllChips ? models : models.slice(0, MODEL_CHIP_LIMIT);
  const hiddenChipCount = Math.max(0, models.length - MODEL_CHIP_LIMIT);

  const renderModelDetailRow = (model: CustomChannelModel) => {
    const testState = testStates[model.id];
    return (
      <div key={model.id} className={styles.addedModelRow}>
        <span className={styles.addedModelIdentity}>
          <code className={styles.addedModelId}>{model.id}</code>
          {model.name && model.name !== model.id ? (
            <span className={styles.addedModelName}>{model.name}</span>
          ) : null}
        </span>
        <label className={styles.apiIdField}>
          <Input
            size="small"
            value={model.apiId}
            placeholder={t('plugins.accounts.custom.modelsEditor.manualApiId')}
            aria-label={t('plugins.accounts.custom.modelsEditor.manualApiId')}
            onChange={(event) => updateApiId(model.id, event.target.value)}
          />
        </label>
        <span className={styles.modelTestSlot}>
          {testState?.status === 'testing' ? (
            <span className={styles.testPending}>{t('common.loading')}</span>
          ) : testState?.status === 'success' ? (
            <span className={styles.testSuccess}>
              <CheckCircle2 size={12} aria-hidden="true" />
              {typeof testState.latencyMs === 'number'
                ? t('plugins.accounts.custom.modelsEditor.testOkMs', {
                  ms: testState.latencyMs,
                })
                : t('plugins.accounts.custom.modelsEditor.testOk')}
            </span>
          ) : testState?.status === 'error' ? (
            <Tooltip title={testState.error}>
              <span className={styles.testError}>
                <CircleAlert size={12} aria-hidden="true" />
                {t('plugins.accounts.custom.modelsEditor.testFailed')}
              </span>
            </Tooltip>
          ) : null}
        </span>
        <span className={styles.addedModelActions}>
          <Tooltip title={t('plugins.accounts.custom.modelsEditor.testModel')}>
            <button
              type="button"
              className={styles.rowIconButton}
              aria-label={t('plugins.accounts.custom.modelsEditor.testModel')}
              disabled={
                testState?.status === 'testing' || !canUseUpstream
              }
              onClick={() => void handleTestModel(model)}
            >
              <Wand2 size={14} aria-hidden="true" />
            </button>
          </Tooltip>
          <Tooltip title={t('plugins.accounts.custom.modelsEditor.removeModel')}>
            <button
              type="button"
              className={`${styles.rowIconButton} ${styles.rowIconButtonDanger}`}
              aria-label={t('plugins.accounts.custom.modelsEditor.removeModel')}
              onClick={() => handleRemoveModel(model.id)}
            >
              <Trash2 size={14} aria-hidden="true" />
            </button>
          </Tooltip>
        </span>
      </div>
    );
  };

  const renderManualAddRow = () => (
    <div className={styles.manualAddRow}>
      <Input
        value={manualModelId}
        onChange={(event) => {
          setManualModelId(event.target.value);
          setManualError(null);
        }}
        onPressEnter={handleAddManual}
        placeholder={t('plugins.accounts.custom.modelsEditor.manualId')}
        aria-label={t('plugins.accounts.custom.modelsEditor.manualId')}
      />
      {mode === 'detailed' ? (
        <Input
          value={manualApiId}
          onChange={(event) => setManualApiId(event.target.value)}
          onPressEnter={handleAddManual}
          placeholder={t('plugins.accounts.custom.modelsEditor.manualApiId')}
          aria-label={t('plugins.accounts.custom.modelsEditor.manualApiId')}
        />
      ) : null}
      <button
        type="button"
        className={`${styles.smallButton} ${styles.smallButtonPrimary}`}
        disabled={!manualModelId.trim()}
        onClick={handleAddManual}
      >
        <Plus size={13} aria-hidden="true" />
        <span>{t('common.add')}</span>
      </button>
      <button
        type="button"
        className={`${styles.smallButton} ${
          openPanel === 'batch' ? styles.smallButtonActive : ''
        }`}
        aria-pressed={openPanel === 'batch'}
        onClick={() => setOpenPanel(openPanel === 'batch' ? null : 'batch')}
      >
        <ListPlus size={13} aria-hidden="true" />
        <span>{t('plugins.accounts.custom.modelsEditor.batchAction')}</span>
      </button>
      {mode === 'detailed' ? (
        <button
          type="button"
          className={`${styles.smallButton} ${
            openPanel === 'preset' ? styles.smallButtonActive : ''
          }`}
          aria-pressed={openPanel === 'preset'}
          onClick={() => setOpenPanel(openPanel === 'preset' ? null : 'preset')}
        >
          <Sparkles size={13} aria-hidden="true" />
          <span>{t('plugins.accounts.custom.modelsEditor.presetAction')}</span>
        </button>
      ) : null}
    </div>
  );

  const renderPresetPanel = () => (openPanel === 'preset' ? (
    <div className={styles.inlinePanel}>
      <div className={styles.inlinePanelHeader}>
        <span className={styles.inlinePanelTitle}>
          {t('plugins.accounts.custom.modelsEditor.presetTitle')}
        </span>
        <Input
          allowClear
          size="small"
          value={presetSearch}
          onChange={(event) => setPresetSearch(event.target.value)}
          prefix={<Search size={13} aria-hidden="true" />}
          placeholder={t('plugins.accounts.custom.modelsEditor.presetSearch')}
          className={styles.fetchSearch}
        />
      </div>
      <p className={styles.inlineHint}>
        {t('plugins.accounts.custom.modelsEditor.presetHint')}
      </p>

      {presetModels.length === 0 ? (
        <div className={styles.inlineEmpty}>
          {t('plugins.accounts.custom.modelsEditor.presetEmpty')}
        </div>
      ) : (
        <>
          <div className={styles.fetchList}>
            <div className={styles.fetchListHeader}>
              <Checkbox
                checked={allPresetsSelected}
                indeterminate={somePresetsSelected}
                onChange={(event) => toggleAllPresets(event.target.checked)}
              >
                {t('plugins.accounts.custom.modelsEditor.selectAll')}
              </Checkbox>
              <span className={styles.modelsHint}>
                {t('plugins.accounts.custom.modelsEditor.selectedCount', {
                  count: presetSelection.size,
                })}
              </span>
            </div>
            {filteredPresets.length === 0 ? (
              <div className={styles.inlineEmpty}>
                {t('plugins.accounts.custom.modelsEditor.fetchEmptyFiltered')}
              </div>
            ) : filteredPresets.map((preset) => {
              const alreadyAdded = existingIds.has(preset.id);
              return (
                <label
                  key={preset.id}
                  className={`${styles.fetchRow} ${
                    alreadyAdded ? styles.fetchRowDisabled : ''
                  }`}
                >
                  <Checkbox
                    checked={alreadyAdded || presetSelection.has(preset.id)}
                    disabled={alreadyAdded}
                    onChange={(event) =>
                      togglePresetSelection(preset.id, event.target.checked)}
                  />
                  <span className={styles.fetchRowBody}>
                    <code className={styles.fetchRowId}>{preset.id}</code>
                    {preset.name && preset.name !== preset.id ? (
                      <span className={styles.fetchRowName}>{preset.name}</span>
                    ) : null}
                  </span>
                  {alreadyAdded ? (
                    <span className={styles.addedBadge}>
                      {t('plugins.accounts.custom.modelsEditor.alreadyAdded')}
                    </span>
                  ) : null}
                </label>
              );
            })}
          </div>
          <div className={styles.inlinePanelFooter}>
            <button
              type="button"
              className={`${styles.smallButton} ${styles.smallButtonPrimary}`}
              disabled={presetSelection.size === 0}
              onClick={handleAddPresets}
            >
              <Plus size={13} aria-hidden="true" />
              <span>
                {t('plugins.accounts.custom.modelsEditor.addSelected', {
                  count: presetSelection.size,
                })}
              </span>
            </button>
          </div>
        </>
      )}
    </div>
  ) : null);

  const renderBatchPanel = () => (openPanel === 'batch' ? (
    <div className={styles.inlinePanel}>
      <div className={styles.inlinePanelHeader}>
        <span className={styles.inlinePanelTitle}>
          {t('plugins.accounts.custom.modelsEditor.batchTitle')}
        </span>
      </div>
      <p className={styles.inlineHint}>
        {t('plugins.accounts.custom.modelsEditor.batchHint')}
      </p>
      <TextArea
        rows={3}
        value={batchText}
        onChange={(event) => setBatchText(event.target.value)}
        placeholder={t('plugins.accounts.custom.modelsEditor.batchPlaceholder')}
        className={styles.batchTextarea}
      />
      <div className={styles.inlinePanelFooter}>
        <button
          type="button"
          className={`${styles.smallButton} ${styles.smallButtonPrimary}`}
          disabled={batchParsedCount === 0}
          onClick={handleAddBatch}
        >
          <Plus size={13} aria-hidden="true" />
          <span>
            {t('plugins.accounts.custom.modelsEditor.batchSubmit', {
              count: batchParsedCount,
            })}
          </span>
        </button>
      </div>
    </div>
  ) : null);

  const renderInlineModels = () => (
    <div className={styles.modelChips}>
      {visibleChipModels.map((model) => {
        const aliasLabel = customChannelModelAliasLabel(model);
        const hasAlias = aliasLabel !== model.id;
        return (
          <span key={model.id} className={styles.modelChip}>
            <Tooltip
              title={hasAlias
                ? t('plugins.accounts.custom.modelsEditor.aliasTooltip', {
                  alias: model.apiId,
                })
                : undefined}
            >
              <span className={styles.modelChipBody}>
                <code className={styles.modelChipId}>{model.id}</code>
                {hasAlias ? (
                  <>
                    <span className={styles.modelChipArrow} aria-hidden="true">→</span>
                    <code className={styles.modelChipAlias}>{model.apiId}</code>
                  </>
                ) : null}
              </span>
            </Tooltip>
            <button
              type="button"
              className={styles.modelChipRemove}
              aria-label={t('plugins.accounts.custom.modelsEditor.removeModel')}
              onClick={() => handleRemoveModel(model.id)}
            >
              <X size={11} aria-hidden="true" />
            </button>
          </span>
        );
      })}
      {hiddenChipCount > 0 ? (
        <button
          type="button"
          className={styles.moreChipButton}
          onClick={() => setShowAllChips((current) => !current)}
        >
          {showAllChips
            ? t('plugins.accounts.custom.modelsEditor.showLess')
            : t('plugins.accounts.custom.modelsEditor.showMore', {
              count: hiddenChipCount,
            })}
        </button>
      ) : null}
      <button
        type="button"
        className={styles.smallButton}
        onClick={handleClearModels}
      >
        <Trash2 size={12} aria-hidden="true" />
        <span>{t('plugins.accounts.custom.modelsEditor.clearAll')}</span>
      </button>
    </div>
  );

  const renderDetailedModels = () => (
    <>
      <div className={styles.supportedHeader}>
        <span className={styles.supportedTitle}>
          {t('plugins.accounts.custom.modelsEditor.supportedTitle')}
        </span>
        <div className={styles.supportedActions}>
          <button
            type="button"
            className={styles.smallButton}
            disabled={models.length === 0}
            onClick={handleClearModels}
          >
            <Trash2 size={12} aria-hidden="true" />
            <span>{t('plugins.accounts.custom.modelsEditor.clearAll')}</span>
          </button>
        </div>
      </div>

      {models.length === 0 ? (
        <div className={styles.inlineEmpty}>
          {t('plugins.accounts.custom.modelsEditor.empty')}
        </div>
      ) : (
        <>
          <Input
            allowClear
            size="small"
            value={modelSearch}
            onChange={(event) => setModelSearch(event.target.value)}
            prefix={<Search size={13} aria-hidden="true" />}
            placeholder={t('plugins.accounts.custom.modelsEditor.searchSupported')}
            className={styles.addedSearch}
          />
          {filteredAddedModels.length === 0 ? (
            <div className={styles.inlineEmpty}>
              {t('plugins.accounts.custom.modelsEditor.filteredEmpty')}
            </div>
          ) : (
            <div className={styles.addedModelsList}>
              {filteredAddedModels.map(renderModelDetailRow)}
            </div>
          )}
        </>
      )}
    </>
  );

  const renderAutoSync = () => (onAutoSyncChange ? (
    <div className={styles.autoSyncSection}>
      <div className={styles.autoSyncTopRow}>
        <Checkbox
          checked={Boolean(autoSyncModels)}
          onChange={(event) => onAutoSyncChange({
            autoSyncModels: event.target.checked,
          })}
        >
          {t('plugins.accounts.custom.modelsEditor.autoSyncLabel')}
        </Checkbox>
        <Tooltip title={t('plugins.accounts.custom.modelsEditor.autoSyncHelp')}>
          <CircleHelp
            size={13}
            className={styles.helpIcon}
            aria-label={t('plugins.accounts.custom.modelsEditor.autoSyncHelp')}
          />
        </Tooltip>
        <button
          type="button"
          className={`${styles.smallButton} ${styles.autoSyncButton}`}
          disabled={!canUseUpstream || syncing}
          onClick={() => void handleSyncNow()}
        >
          <RefreshCw
            size={13}
            aria-hidden="true"
            className={syncing ? styles.spinningIcon : undefined}
          />
          <span>
            {syncing
              ? t('plugins.accounts.custom.modelsEditor.syncing')
              : t('plugins.accounts.custom.modelsEditor.syncNow')}
          </span>
        </button>
      </div>
      <div className={styles.autoSyncPatternRow}>
        <span className={styles.fieldLabel}>
          {t('plugins.accounts.custom.modelsEditor.autoSyncPatternLabel')}
        </span>
        <Input
          size="small"
          value={autoSyncModelPattern ?? ''}
          onChange={(event) => onAutoSyncChange({
            autoSyncModelPattern: event.target.value,
          })}
          placeholder={t('plugins.accounts.custom.modelsEditor.autoSyncPatternPlaceholder')}
        />
      </div>
      <span className={styles.sectionHint}>
        {t('plugins.accounts.custom.modelsEditor.autoSyncPatternHint')}
      </span>
    </div>
  ) : null);

  const renderQuickFetch = () => (
    <div className={styles.quickFetchRow}>
      <span className={styles.quickFetchLabel}>
        {t('plugins.accounts.custom.modelsEditor.quickAddTitle')}
      </span>
      <Tooltip
        title={!canUseUpstream
          ? t('plugins.accounts.custom.modelsEditor.credentialHint')
          : undefined}
      >
        <span className={styles.quickFetchHost}>
          <button
            type="button"
            className={`${styles.toolButton} ${
              fetchDrawerOpen ? styles.toolButtonActive : ''
            }`}
            aria-pressed={fetchDrawerOpen}
            disabled={!canUseUpstream}
            onClick={onRequestFetch}
          >
            <CloudDownload size={14} aria-hidden="true" />
            <span>{t('plugins.accounts.custom.modelsEditor.fetchShort')}</span>
          </button>
        </span>
      </Tooltip>
      {mode === 'inline' ? (
        <button
          type="button"
          className={`${styles.smallButton} ${
            openPanel === 'preset' ? styles.smallButtonActive : ''
          }`}
          aria-pressed={openPanel === 'preset'}
          onClick={() => setOpenPanel(openPanel === 'preset' ? null : 'preset')}
        >
          <Sparkles size={13} aria-hidden="true" />
          <span>{t('plugins.accounts.custom.modelsEditor.presetAction')}</span>
        </button>
      ) : null}
    </div>
  );

  if (mode === 'inline') {
    return (
      <div className={`${styles.formFieldRow} ${styles.editorFieldRow} ${styles.modelsFieldRow}`}>
        <span className={styles.formLabel}>
          {t('plugins.accounts.custom.modelsEditor.supportedTitle')}
        </span>
        <div className={styles.modelsControlStack}>
          {renderManualAddRow()}
          {manualError ? <div className={styles.formError}>{manualError}</div> : null}
          {renderBatchPanel()}
          {models.length === 0 ? (
            <div className={styles.inlineEmpty}>
              {t('plugins.accounts.custom.modelsEditor.empty')}
            </div>
          ) : renderInlineModels()}
          {renderAutoSync()}
          {renderQuickFetch()}
          {renderPresetPanel()}
        </div>
      </div>
    );
  }

  return (
    <div className={styles.modelsEditor}>
      <div className={styles.modelsHeader}>
        <div className={styles.modelsTitleGroup}>
          <h3 className={styles.modelsTitle}>
            {t('plugins.accounts.custom.modelsEditor.title')}
          </h3>
          <span className={styles.modelsHint}>
            {t('plugins.accounts.custom.modelsEditor.hint')}
          </span>
        </div>
        <span className={styles.modelsCount}>
          {t('plugins.accounts.custom.modelsEditor.count', { count: models.length })}
        </span>
      </div>

      {renderManualAddRow()}
      {manualError ? <div className={styles.formError}>{manualError}</div> : null}
      {renderBatchPanel()}
      {renderPresetPanel()}
      {renderDetailedModels()}
      {renderAutoSync()}
      {renderQuickFetch()}
    </div>
  );
};

export default ChannelModelsEditor;
