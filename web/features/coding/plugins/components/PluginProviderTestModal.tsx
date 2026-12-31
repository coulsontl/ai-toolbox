import React from 'react';
import { Checkbox, Input, Modal, Tooltip } from '@/ui';
import { Play, Search } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  testPluginProviderModel,
  type PluginProviderModel,
  type PluginProviderRow,
} from '@/services';
import {
  formatPluginError,
  pluginModelKindForTest,
  pluginModelSupportsTest,
} from '../utils/pluginFormatters';
import styles from './CustomChannelModals.module.less';

interface PluginProviderTestModalProps {
  open: boolean;
  provider: PluginProviderRow | null;
  onClose: () => void;
}

interface ModelTestState {
  status: 'testing' | 'success' | 'error';
  latencyMs?: number;
  error?: string;
}

/** Batch connectivity tests for the chat, embedding and rerank models of one plugin channel. */
const PluginProviderTestModal: React.FC<PluginProviderTestModalProps> = ({
  open,
  provider,
  onClose,
}) => {
  const { t } = useTranslation();

  const lastInitRef = React.useRef<string | null>(null);
  const [search, setSearch] = React.useState('');
  const [selected, setSelected] = React.useState<Set<string>>(new Set());
  const [testStates, setTestStates] = React.useState<Record<string, ModelTestState>>({});

  React.useEffect(() => {
    if (!open) {
      lastInitRef.current = null;
      return;
    }
    if (!provider || lastInitRef.current === provider.id) {
      return;
    }
    lastInitRef.current = provider.id;
    setSearch('');
    setSelected(new Set());
    setTestStates({});
  }, [open, provider]);

  const models = React.useMemo<PluginProviderModel[]>(
    () => (provider?.models ?? []).filter(pluginModelSupportsTest),
    [provider?.models],
  );

  const filteredModels = React.useMemo(() => {
    const needle = search.trim().toLowerCase();
    if (!needle) {
      return models;
    }
    return models.filter((model) => (
      model.id.toLowerCase().includes(needle)
      || (model.name ?? '').toLowerCase().includes(needle)
      || (model.apiId ?? '').toLowerCase().includes(needle)
    ));
  }, [models, search]);

  const selectedModels = models.filter((model) => selected.has(model.id));
  const visibleIds = filteredModels.map((model) => model.id);
  const allVisibleSelected = visibleIds.length > 0
    && visibleIds.every((id) => selected.has(id));
  const someVisibleSelected = visibleIds.some((id) => selected.has(id));

  const toggleModel = (modelId: string, checked: boolean) => {
    setSelected((current) => {
      const next = new Set(current);
      if (checked) {
        next.add(modelId);
      } else {
        next.delete(modelId);
      }
      return next;
    });
  };

  const toggleAllVisible = (checked: boolean) => {
    setSelected((current) => {
      const next = new Set(current);
      for (const id of visibleIds) {
        if (checked) {
          next.add(id);
        } else {
          next.delete(id);
        }
      }
      return next;
    });
  };

  const runTests = async (targets: PluginProviderModel[]) => {
    if (!provider || targets.length === 0) {
      return;
    }
    setTestStates((current) => {
      const next = { ...current };
      for (const model of targets) {
        next[model.id] = { status: 'testing' };
      }
      return next;
    });
    await Promise.all(targets.map(async (model) => {
      try {
        const result = await testPluginProviderModel({
          providerId: provider.id,
          pluginSpec: provider.spec || undefined,
          modelId: model.id,
        });
        setTestStates((current) => ({
          ...current,
          [model.id]: result.success
            ? { status: 'success', latencyMs: result.latencyMs }
            : {
              status: 'error',
              error: result.error || t('plugins.accounts.modelTest.statusFailed'),
            },
        }));
      } catch (error) {
        setTestStates((current) => ({
          ...current,
          [model.id]: { status: 'error', error: formatPluginError(error) },
        }));
      }
    }));
  };

  const renderStatus = (state?: ModelTestState) => {
    if (state?.status === 'testing') {
      return (
        <span className={`${styles.testStatusPill} ${styles.testStatusTesting}`}>
          {t('plugins.accounts.modelTest.statusTesting')}
        </span>
      );
    }
    if (state?.status === 'success') {
      return (
        <span className={`${styles.testStatusPill} ${styles.testStatusSuccess}`}>
          {t('plugins.accounts.modelTest.statusSuccess')}
        </span>
      );
    }
    if (state?.status === 'error') {
      return (
        <span className={`${styles.testStatusPill} ${styles.testStatusError}`}>
          {t('plugins.accounts.modelTest.statusFailed')}
        </span>
      );
    }
    return (
      <span className={`${styles.testStatusPill} ${styles.testStatusIdle}`}>
        {t('plugins.accounts.modelTest.statusIdle')}
      </span>
    );
  };

  const renderDetail = (state?: ModelTestState) => {
    if (state?.status === 'testing') {
      return <span className={styles.testPending}>{t('common.loading')}</span>;
    }
    if (state?.status === 'success') {
      return (
        <span className={styles.testSuccess}>
          {typeof state.latencyMs === 'number'
            ? t('plugins.accounts.modelTest.testOkMs', { ms: state.latencyMs })
            : t('plugins.accounts.modelTest.testOk')}
        </span>
      );
    }
    if (state?.status === 'error') {
      return (
        <Tooltip title={state.error}>
          <span className={`${styles.testError} ${styles.modelTestDetail}`}>
            {state.error || t('plugins.accounts.modelTest.statusFailed')}
          </span>
        </Tooltip>
      );
    }
    return null;
  };

  return (
    <Modal
      open={open && Boolean(provider)}
      title={provider
        ? t('plugins.accounts.modelTest.title', { name: provider.name || provider.id })
        : ''}
      width="min(920px, 92vw)"
      footer={null}
      // Rendered as a sibling of PluginProviderDetailDrawer, so it does not
      // inherit the drawer's elevated ZIndexContext; stay above the drawer's
      // default z-index (1000) when opened from inside the drawer.
      zIndex={1100}
      onCancel={onClose}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        <div className={styles.modalToolbar}>
          <Input
            allowClear
            value={search}
            onChange={(event) => setSearch(event.target.value)}
            prefix={<Search size={14} aria-hidden="true" />}
            placeholder={t('plugins.accounts.modelTest.searchPlaceholder')}
            aria-label={t('plugins.accounts.modelTest.searchPlaceholder')}
            className={styles.modalSearch}
          />
          <span className={styles.toolbarSpacer} />
          <span className={styles.selectionCount}>
            {t('plugins.accounts.modelTest.selected', { count: selected.size })}
          </span>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            disabled={selectedModels.length === 0}
            onClick={() => void runTests(selectedModels)}
          >
            <Play size={14} aria-hidden="true" />
            <span>
              {t('plugins.accounts.modelTest.runSelected', {
                count: selectedModels.length,
              })}
            </span>
          </button>
        </div>

        {models.length === 0 ? (
          <div className={styles.inlineEmpty}>
            <div>{t('plugins.accounts.modelTest.empty')}</div>
            <div className={styles.inlineHint}>
              {t('plugins.accounts.modelTest.emptyHint')}
            </div>
          </div>
        ) : filteredModels.length === 0 ? (
          <div className={styles.inlineEmpty}>
            {t('plugins.accounts.modelTest.filteredEmpty')}
          </div>
        ) : (
          <div className={styles.testList}>
            <div className={styles.modelTestHeader}>
              <span className={styles.modelTestNameHeader}>
                <Checkbox
                  checked={allVisibleSelected}
                  indeterminate={!allVisibleSelected && someVisibleSelected}
                  onChange={(event) => toggleAllVisible(event.target.checked)}
                  aria-label={t('plugins.accounts.modelTest.selectAll')}
                />
                <span>{t('plugins.accounts.modelTest.columnModel')}</span>
              </span>
            </div>
            {filteredModels.map((model) => {
              const state = testStates[model.id];
              const displayName = model.name || model.id;
              const showId = Boolean(model.name) && model.name !== model.id;
              const modelKind = pluginModelKindForTest(model);
              return (
                <div key={model.id} className={styles.modelTestRow}>
                  <span className={styles.modelTestModelCell}>
                    <Checkbox
                      checked={selected.has(model.id)}
                      onChange={(event) => toggleModel(model.id, event.target.checked)}
                      aria-label={t('plugins.accounts.modelTest.selectModel', {
                        model: model.id,
                      })}
                    />
                    <span className={styles.modelTestNameLine}>
                      <span className={styles.modelTestName} title={displayName}>
                        {displayName}
                      </span>
                      {showId ? (
                        <span className={styles.modelTestIdInline} title={model.id}>
                          ({model.id})
                        </span>
                      ) : null}
                      {modelKind === 'embedding' || modelKind === 'rerank' ? (
                        <span className={styles.modelTestKindTag}>
                          {modelKind === 'embedding'
                            ? t('plugins.routes.modelType.embedding')
                            : t('plugins.routes.modelType.rerank')}
                        </span>
                      ) : null}
                    </span>
                  </span>
                  <span className={styles.modelTestState}>
                    {renderStatus(state)}
                    {renderDetail(state)}
                    <Tooltip title={t('plugins.accounts.modelTest.test')}>
                      <button
                        type="button"
                        className={styles.rowIconButton}
                        aria-label={t('plugins.accounts.modelTest.test')}
                        disabled={state?.status === 'testing'}
                        onClick={() => void runTests([model])}
                      >
                        <Play size={14} aria-hidden="true" />
                      </button>
                    </Tooltip>
                  </span>
                </div>
              );
            })}
          </div>
        )}

        <div className={styles.footerActions}>
          <button
            type="button"
            className={styles.actionButton}
            onClick={onClose}
          >
            {t('common.close')}
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default PluginProviderTestModal;
