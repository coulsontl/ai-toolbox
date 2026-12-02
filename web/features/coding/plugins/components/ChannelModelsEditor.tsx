import React from 'react';
import { App, Checkbox, Input, Spin, Tooltip } from 'antd';
import {
  CheckCircle2,
  CircleAlert,
  CloudDownload,
  ListPlus,
  Plus,
  Search,
  Sparkles,
  Trash2,
  Wand2,
} from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  fetchCustomChannelModels,
  testCustomChannelModel,
  type CustomChannelFetchedModel,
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
  mergeCustomChannelModels,
  parseCustomChannelModelIds,
} from '../utils/customChannelHelpers';
import { formatPluginError } from '../utils/pluginFormatters';
import styles from './CustomChannelModals.module.less';

interface ChannelModelsEditorProps {
  /** Existing channel id; lets fetch/test reuse the stored API key. */
  channelId?: string;
  protocol: CustomChannelProtocol;
  baseUrl: string;
  /** Freshly typed key; empty on edit means "keep the stored key". */
  apiKey: string;
  models: CustomChannelModel[];
  onChange: (models: CustomChannelModel[]) => void;
}

interface ModelTestState {
  status: 'testing' | 'success' | 'error';
  latencyMs?: number;
  error?: string;
}

type InlinePanel = 'fetch' | 'preset' | 'batch' | null;

const ChannelModelsEditor: React.FC<ChannelModelsEditorProps> = ({
  channelId,
  protocol,
  baseUrl,
  apiKey,
  models,
  onChange,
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

  const [fetching, setFetching] = React.useState(false);
  const [fetchError, setFetchError] = React.useState<string | null>(null);
  const [fetchedModels, setFetchedModels] = React.useState<CustomChannelFetchedModel[]>([]);
  const [fetchSelection, setFetchSelection] = React.useState<Set<string>>(() => new Set());
  const [fetchSearch, setFetchSearch] = React.useState('');
  const [fetchOnlyMissing, setFetchOnlyMissing] = React.useState(true);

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

  const filteredAddedModels = React.useMemo(() => {
    const needle = modelSearch.trim().toLowerCase();
    if (!needle) {
      return models;
    }
    return models.filter((model) =>
      `${model.id} ${model.name} ${model.apiId}`.toLowerCase().includes(needle));
  }, [modelSearch, models]);

  const filteredFetchedModels = React.useMemo(() => {
    const needle = fetchSearch.trim().toLowerCase();
    return fetchedModels.filter((model) => {
      if (fetchOnlyMissing && existingIds.has(model.id)) {
        return false;
      }
      if (!needle) {
        return true;
      }
      return `${model.id} ${model.name ?? ''} ${model.ownedBy ?? ''}`
        .toLowerCase()
        .includes(needle);
    });
  }, [existingIds, fetchOnlyMissing, fetchSearch, fetchedModels]);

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

  const handleAddFetched = () => {
    const additions = fetchedModels
      .filter((model) => fetchSelection.has(model.id))
      .map((model) => ({
        id: model.id,
        name: model.name?.trim() || model.id,
        apiId: model.id,
      }));
    if (additions.length === 0) {
      return;
    }
    applyModels(mergeCustomChannelModels(models, additions));
    setFetchSelection(new Set());
    setOpenPanel(null);
    message.success(t('plugins.accounts.custom.modelsEditor.fetchAdded', {
      count: additions.length,
    }));
  };

  const handleAddPresets = () => {
    const additions = presetModels
      .filter((preset) => presetSelection.has(preset.id))
      .map((preset) => ({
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

  const handleFetch = async () => {
    setFetching(true);
    setFetchError(null);
    try {
      const response = await fetchCustomChannelModels(credentials);
      setFetchedModels(response.models);
      setFetchSelection(new Set());
      if (response.models.length === 0) {
        message.info(t('plugins.accounts.custom.modelsEditor.fetchEmpty'));
      }
    } catch (error) {
      setFetchError(formatPluginError(error));
    } finally {
      setFetching(false);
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

  const toggleFetchSelection = (modelId: string, checked: boolean) => {
    setFetchSelection((current) => {
      const next = new Set(current);
      if (checked) {
        next.add(modelId);
      } else {
        next.delete(modelId);
      }
      return next;
    });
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

  const selectableFetchedIds = filteredFetchedModels
    .filter((model) => !existingIds.has(model.id))
    .map((model) => model.id);
  const allFetchedSelected = selectableFetchedIds.length > 0
    && selectableFetchedIds.every((id) => fetchSelection.has(id));
  const someFetchedSelected = selectableFetchedIds.some((id) => fetchSelection.has(id))
    && !allFetchedSelected;

  const toggleAllFetched = (checked: boolean) => {
    setFetchSelection((current) => {
      const next = new Set(current);
      for (const id of selectableFetchedIds) {
        if (checked) {
          next.add(id);
        } else {
          next.delete(id);
        }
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

      <div className={styles.modelsToolbar}>
        <button
          type="button"
          className={`${styles.toolButton} ${
            openPanel === 'fetch' ? styles.toolButtonActive : ''
          }`}
          aria-pressed={openPanel === 'fetch'}
          disabled={!canUseUpstream}
          title={!canUseUpstream
            ? t('plugins.accounts.custom.modelsEditor.credentialHint')
            : undefined}
          onClick={() => setOpenPanel(openPanel === 'fetch' ? null : 'fetch')}
        >
          <CloudDownload size={14} aria-hidden="true" />
          <span>{t('plugins.accounts.custom.modelsEditor.fetchAction')}</span>
        </button>
        <button
          type="button"
          className={`${styles.toolButton} ${
            openPanel === 'preset' ? styles.toolButtonActive : ''
          }`}
          aria-pressed={openPanel === 'preset'}
          onClick={() => setOpenPanel(openPanel === 'preset' ? null : 'preset')}
        >
          <Sparkles size={14} aria-hidden="true" />
          <span>{t('plugins.accounts.custom.modelsEditor.presetAction')}</span>
        </button>
        <button
          type="button"
          className={`${styles.toolButton} ${
            openPanel === 'batch' ? styles.toolButtonActive : ''
          }`}
          aria-pressed={openPanel === 'batch'}
          onClick={() => setOpenPanel(openPanel === 'batch' ? null : 'batch')}
        >
          <ListPlus size={14} aria-hidden="true" />
          <span>{t('plugins.accounts.custom.modelsEditor.batchAction')}</span>
        </button>
      </div>

      {openPanel === 'fetch' ? (
        <div className={styles.inlinePanel}>
          <div className={styles.inlinePanelHeader}>
            <span className={styles.inlinePanelTitle}>
              {t('plugins.accounts.custom.modelsEditor.fetchTitle')}
            </span>
            <button
              type="button"
              className={styles.smallButton}
              disabled={fetching}
              onClick={() => void handleFetch()}
            >
              <CloudDownload size={13} aria-hidden="true" />
              <span>
                {fetching
                  ? t('plugins.accounts.custom.modelsEditor.fetching')
                  : fetchedModels.length > 0
                    ? t('plugins.accounts.custom.modelsEditor.refetch')
                    : t('plugins.accounts.custom.modelsEditor.fetch')}
              </span>
            </button>
          </div>
          <p className={styles.inlineHint}>
            {t('plugins.accounts.custom.modelsEditor.fetchHint')}
          </p>

          {fetchError ? (
            <div className={styles.inlineError}>
              <CircleAlert size={13} aria-hidden="true" />
              <span>{t('plugins.accounts.custom.modelsEditor.fetchFailed', { error: fetchError })}</span>
            </div>
          ) : null}

          {fetchedModels.length > 0 ? (
            <>
              <div className={styles.fetchToolbar}>
                <Input
                  allowClear
                  size="small"
                  value={fetchSearch}
                  onChange={(event) => setFetchSearch(event.target.value)}
                  prefix={<Search size={13} aria-hidden="true" />}
                  placeholder={t('plugins.accounts.custom.modelsEditor.fetchSearch')}
                  className={styles.fetchSearch}
                />
                <Checkbox
                  checked={fetchOnlyMissing}
                  onChange={(event) => setFetchOnlyMissing(event.target.checked)}
                >
                  {t('plugins.accounts.custom.modelsEditor.onlyMissing')}
                </Checkbox>
                <span className={styles.fetchCount}>
                  {t('plugins.accounts.custom.modelsEditor.selectedCount', {
                    count: fetchSelection.size,
                  })}
                </span>
                <button
                  type="button"
                  className={styles.smallButton}
                  onClick={() => setFetchSelection(new Set())}
                >
                  {t('plugins.accounts.custom.modelsEditor.clearSelection')}
                </button>
              </div>
              <div className={styles.fetchList}>
                <div className={styles.fetchListHeader}>
                  <Checkbox
                    checked={allFetchedSelected}
                    indeterminate={someFetchedSelected}
                    onChange={(event) => toggleAllFetched(event.target.checked)}
                  >
                    {t('plugins.accounts.custom.modelsEditor.selectAll')}
                  </Checkbox>
                  <span className={styles.modelsHint}>
                    {t('plugins.accounts.custom.modelsEditor.fetchTotal', {
                      total: fetchedModels.length,
                    })}
                  </span>
                </div>
                {filteredFetchedModels.length === 0 ? (
                  <div className={styles.inlineEmpty}>
                    {t('plugins.accounts.custom.modelsEditor.fetchEmptyFiltered')}
                  </div>
                ) : filteredFetchedModels.map((model) => {
                  const alreadyAdded = existingIds.has(model.id);
                  return (
                    <label
                      key={model.id}
                      className={`${styles.fetchRow} ${
                        alreadyAdded ? styles.fetchRowDisabled : ''
                      }`}
                    >
                      <Checkbox
                        checked={alreadyAdded || fetchSelection.has(model.id)}
                        disabled={alreadyAdded}
                        onChange={(event) =>
                          toggleFetchSelection(model.id, event.target.checked)}
                      />
                      <span className={styles.fetchRowBody}>
                        <code className={styles.fetchRowId}>{model.id}</code>
                        {model.name && model.name !== model.id ? (
                          <span className={styles.fetchRowName}>{model.name}</span>
                        ) : null}
                      </span>
                      {model.ownedBy ? (
                        <span className={styles.fetchRowOwner}>{model.ownedBy}</span>
                      ) : null}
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
                  disabled={fetchSelection.size === 0}
                  onClick={handleAddFetched}
                >
                  <Plus size={13} aria-hidden="true" />
                  <span>
                    {t('plugins.accounts.custom.modelsEditor.addSelected', {
                      count: fetchSelection.size,
                    })}
                  </span>
                </button>
              </div>
            </>
          ) : fetching ? (
            <div className={styles.inlineLoading}>
              <Spin size="small" />
              <span>{t('common.loading')}</span>
            </div>
          ) : null}
        </div>
      ) : null}

      {openPanel === 'preset' ? (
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
      ) : null}

      {openPanel === 'batch' ? (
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
      ) : null}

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
        <Input
          value={manualApiId}
          onChange={(event) => setManualApiId(event.target.value)}
          onPressEnter={handleAddManual}
          placeholder={t('plugins.accounts.custom.modelsEditor.manualApiId')}
          aria-label={t('plugins.accounts.custom.modelsEditor.manualApiId')}
        />
        <button
          type="button"
          className={`${styles.smallButton} ${styles.smallButtonPrimary}`}
          disabled={!manualModelId.trim()}
          onClick={handleAddManual}
        >
          <Plus size={13} aria-hidden="true" />
          <span>{t('common.add')}</span>
        </button>
      </div>
      {manualError ? <div className={styles.formError}>{manualError}</div> : null}

      <div className={styles.addedModelsHeader}>
        <span className={styles.modelsHint}>
          {t('plugins.accounts.custom.modelsEditor.addedHint')}
        </span>
        <Input
          allowClear
          size="small"
          value={modelSearch}
          onChange={(event) => setModelSearch(event.target.value)}
          prefix={<Search size={13} aria-hidden="true" />}
          placeholder={t('plugins.accounts.custom.modelsEditor.searchAdded')}
          className={styles.addedSearch}
        />
        <button
          type="button"
          className={styles.smallButton}
          disabled={models.length === 0}
          onClick={handleClearModels}
        >
          <Trash2 size={13} aria-hidden="true" />
          <span>{t('plugins.accounts.custom.modelsEditor.clearAll')}</span>
        </button>
      </div>

      {models.length === 0 ? (
        <div className={styles.inlineEmpty}>
          {t('plugins.accounts.custom.modelsEditor.empty')}
        </div>
      ) : filteredAddedModels.length === 0 ? (
        <div className={styles.inlineEmpty}>
          {t('plugins.accounts.custom.modelsEditor.filteredEmpty')}
        </div>
      ) : (
        <div className={styles.addedModelsList}>
          {filteredAddedModels.map((model) => {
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
                  <span className={styles.apiIdLabel}>
                    {t('plugins.accounts.custom.modelsEditor.apiIdLabel')}
                  </span>
                  <Input
                    size="small"
                    value={model.apiId}
                    placeholder={model.id}
                    aria-label={t('plugins.accounts.custom.modelsEditor.apiIdLabel')}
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
          })}
        </div>
      )}
    </div>
  );
};

export default ChannelModelsEditor;
