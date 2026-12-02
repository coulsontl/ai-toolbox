import React from 'react';
import { App, Checkbox, Input, Modal, Tooltip } from 'antd';
import { Play, Search, Trash2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  testCustomChannelModel,
  updateCustomChannel,
  type CustomChannelModel,
  type CustomChannelView,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import styles from './CustomChannelModals.module.less';

interface CustomChannelTestModalProps {
  open: boolean;
  channel: CustomChannelView | null;
  onClose: () => void;
  onSaved: (channel: CustomChannelView) => void;
}

interface ModelTestState {
  status: 'testing' | 'success' | 'error';
  latencyMs?: number;
  error?: string;
}

/** Batch connectivity tests for the models configured on one channel. */
const CustomChannelTestModal: React.FC<CustomChannelTestModalProps> = ({
  open,
  channel,
  onClose,
  onSaved,
}) => {
  const { t } = useTranslation();
  const { message } = App.useApp();

  const lastInitRef = React.useRef<string | null>(null);
  const [search, setSearch] = React.useState('');
  const [selected, setSelected] = React.useState<Set<string>>(new Set());
  const [testStates, setTestStates] = React.useState<Record<string, ModelTestState>>({});
  const [removing, setRemoving] = React.useState(false);

  React.useEffect(() => {
    if (!open) {
      lastInitRef.current = null;
      return;
    }
    if (!channel || lastInitRef.current === channel.id) {
      return;
    }
    lastInitRef.current = channel.id;
    setSearch('');
    setSelected(new Set());
    setTestStates({});
    setRemoving(false);
  }, [channel, open]);

  const models = channel?.models ?? [];

  const filteredModels = React.useMemo(() => {
    const needle = search.trim().toLowerCase();
    if (!needle) {
      return models;
    }
    return models.filter((model) => (
      model.id.toLowerCase().includes(needle)
      || model.name.toLowerCase().includes(needle)
      || model.apiId.toLowerCase().includes(needle)
    ));
  }, [models, search]);

  const failedModels = models.filter(
    (model) => testStates[model.id]?.status === 'error',
  );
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

  const runTests = async (targets: CustomChannelModel[]) => {
    if (!channel || targets.length === 0) {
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
        const result = await testCustomChannelModel({
          id: channel.id,
          modelId: model.id,
          apiId: model.apiId || undefined,
        });
        setTestStates((current) => ({
          ...current,
          [model.id]: result.success
            ? { status: 'success', latencyMs: result.latencyMs }
            : {
              status: 'error',
              error: result.error || t('plugins.accounts.custom.testModal.statusFailed'),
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

  const handleRemoveFailed = async () => {
    if (!channel || failedModels.length === 0) {
      return;
    }
    const failedIds = new Set(failedModels.map((model) => model.id));
    const remainingModels = channel.models.filter((model) => !failedIds.has(model.id));
    setRemoving(true);
    try {
      const saved = await updateCustomChannel({
        id: channel.id,
        models: remainingModels,
      });
      setTestStates((current) => {
        const next = { ...current };
        for (const id of failedIds) {
          delete next[id];
        }
        return next;
      });
      setSelected((current) => new Set(
        [...current].filter((id) => !failedIds.has(id)),
      ));
      onSaved(saved);
      message.success(t('plugins.accounts.custom.testModal.removeFailedSuccess', {
        count: failedIds.size,
      }));
    } catch (error) {
      message.error(t('plugins.accounts.custom.testModal.removeFailedError', {
        error: formatPluginError(error),
      }));
    } finally {
      setRemoving(false);
    }
  };

  const renderStatus = (state?: ModelTestState) => {
    if (state?.status === 'testing') {
      return (
        <span className={`${styles.testStatusPill} ${styles.testStatusTesting}`}>
          {t('plugins.accounts.custom.testModal.statusTesting')}
        </span>
      );
    }
    if (state?.status === 'success') {
      return (
        <span className={`${styles.testStatusPill} ${styles.testStatusSuccess}`}>
          {t('plugins.accounts.custom.testModal.statusSuccess')}
        </span>
      );
    }
    if (state?.status === 'error') {
      return (
        <span className={`${styles.testStatusPill} ${styles.testStatusError}`}>
          {t('plugins.accounts.custom.testModal.statusFailed')}
        </span>
      );
    }
    return (
      <span className={`${styles.testStatusPill} ${styles.testStatusIdle}`}>
        {t('plugins.accounts.custom.testModal.statusIdle')}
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
            ? t('plugins.accounts.custom.modelsEditor.testOkMs', { ms: state.latencyMs })
            : t('plugins.accounts.custom.modelsEditor.testOk')}
        </span>
      );
    }
    if (state?.status === 'error') {
      return (
        <Tooltip title={state.error}>
          <span className={styles.testError}>
            {state.error || t('plugins.accounts.custom.testModal.statusFailed')}
          </span>
        </Tooltip>
      );
    }
    return <span className={styles.testDetailIdle}>—</span>;
  };

  return (
    <Modal
      open={open && Boolean(channel)}
      title={channel
        ? t('plugins.accounts.custom.testModal.title', { name: channel.name })
        : ''}
      width="min(920px, 92vw)"
      footer={null}
      onCancel={removing ? undefined : onClose}
      mask={{ closable: !removing }}
      rootClassName={styles.modalRoot}
    >
      <div className={styles.content}>
        <div className={styles.modalToolbar}>
          <Input
            allowClear
            value={search}
            onChange={(event) => setSearch(event.target.value)}
            prefix={<Search size={14} aria-hidden="true" />}
            placeholder={t('plugins.accounts.custom.testModal.searchPlaceholder')}
            aria-label={t('plugins.accounts.custom.testModal.searchPlaceholder')}
            className={styles.modalSearch}
          />
          <span className={styles.toolbarSpacer} />
          <span className={styles.selectionCount}>
            {t('plugins.accounts.custom.testModal.selected', { count: selected.size })}
          </span>
          <button
            type="button"
            className={`${styles.actionButton} ${styles.actionButtonPrimary}`}
            disabled={selectedModels.length === 0}
            onClick={() => void runTests(selectedModels)}
          >
            <Play size={14} aria-hidden="true" />
            <span>
              {t('plugins.accounts.custom.testModal.runSelected', {
                count: selectedModels.length,
              })}
            </span>
          </button>
          {failedModels.length > 0 ? (
            <button
              type="button"
              className={`${styles.actionButton} ${styles.actionButtonDangerOutline}`}
              disabled={removing}
              onClick={() => void handleRemoveFailed()}
            >
              <Trash2 size={14} aria-hidden="true" />
              <span>
                {t('plugins.accounts.custom.testModal.removeFailed', {
                  count: failedModels.length,
                })}
              </span>
            </button>
          ) : null}
        </div>

        {models.length === 0 ? (
          <div className={styles.inlineEmpty}>
            <div>{t('plugins.accounts.custom.testModal.empty')}</div>
            <div className={styles.inlineHint}>
              {t('plugins.accounts.custom.testModal.emptyHint')}
            </div>
          </div>
        ) : filteredModels.length === 0 ? (
          <div className={styles.inlineEmpty}>
            {t('plugins.accounts.custom.testModal.filteredEmpty')}
          </div>
        ) : (
          <div className={styles.testList}>
            <div className={styles.testHeader}>
              <span className={styles.checkboxCell}>
                <Checkbox
                  checked={allVisibleSelected}
                  indeterminate={!allVisibleSelected && someVisibleSelected}
                  onChange={(event) => toggleAllVisible(event.target.checked)}
                  aria-label={t('plugins.accounts.custom.testModal.selectAll')}
                />
              </span>
              <span>{t('plugins.accounts.custom.testModal.columnModel')}</span>
              <span>{t('plugins.accounts.custom.testModal.columnStatus')}</span>
              <span>{t('plugins.accounts.custom.testModal.columnDetail')}</span>
              <span className={styles.testHeaderActions}>
                {t('plugins.accounts.custom.testModal.columnActions')}
              </span>
            </div>
            {filteredModels.map((model) => {
              const state = testStates[model.id];
              const upstreamId = model.apiId && model.apiId !== model.id
                ? model.apiId
                : '';
              return (
                <div key={model.id} className={styles.testRow}>
                  <span className={styles.checkboxCell}>
                    <Checkbox
                      checked={selected.has(model.id)}
                      onChange={(event) => toggleModel(model.id, event.target.checked)}
                      aria-label={t('plugins.accounts.custom.testModal.selectModel', {
                        model: model.id,
                      })}
                    />
                  </span>
                  <span className={styles.testModelCell}>
                    <code className={styles.testModelId}>{model.id}</code>
                    {model.name && model.name !== model.id ? (
                      <span className={styles.testModelName}>{model.name}</span>
                    ) : null}
                    {upstreamId ? (
                      <span
                        className={styles.modelApiIdBadge}
                        title={t('plugins.accounts.custom.testModal.apiIdBadge', {
                          apiId: upstreamId,
                        })}
                      >
                        {t('plugins.accounts.custom.testModal.apiIdBadge', {
                          apiId: upstreamId,
                        })}
                      </span>
                    ) : null}
                  </span>
                  <span>{renderStatus(state)}</span>
                  <span className={styles.testDetailCell}>{renderDetail(state)}</span>
                  <span className={styles.testRowActions}>
                    <Tooltip title={t('plugins.accounts.custom.testModal.test')}>
                      <button
                        type="button"
                        className={styles.rowIconButton}
                        aria-label={t('plugins.accounts.custom.testModal.test')}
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
            disabled={removing}
            onClick={onClose}
          >
            {t('common.close')}
          </button>
        </div>
      </div>
    </Modal>
  );
};

export default CustomChannelTestModal;
