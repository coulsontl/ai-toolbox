import React from 'react';
import { Checkbox, Input, InputNumber, Modal, Select } from 'antd';
import { CheckCircle2, Search } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  importPluginModelRoutes,
  type PluginModelRouteImportItem,
  type PluginModelRouteImportResult,
  type PluginProviderRow,
} from '@/services';
import { formatPluginError } from '../utils/pluginFormatters';
import { STANDARD_FORM_MODAL_WIDTH } from '@/components/common/modalLayout';
import { inferImportedModelDeveloper } from '../utils/modelRouteHelpers';
import { normalizeChannelTags } from '../utils/customChannelHelpers';
import PluginIcon from './PluginIcon';
import modalStyles from './PluginModals.module.less';
import styles from './ModelRouterModals.module.less';

interface SelectedModel {
  providerId: string;
  modelId: string;
}

interface ImportChannelModelsModalProps {
  open: boolean;
  providers: PluginProviderRow[];
  /** Model IDs that already have a route; they may be merged instead of created. */
  existingModelIds: ReadonlySet<string>;
  onClose: () => void;
  onImported: (result: PluginModelRouteImportResult) => void;
}

const ImportChannelModelsModal: React.FC<ImportChannelModelsModalProps> = ({
  open,
  providers,
  existingModelIds,
  onClose,
  onImported,
}) => {
  const { t } = useTranslation();

  const initializedRef = React.useRef(false);
  const [selectedProviderId, setSelectedProviderId] = React.useState('');
  const [selectedModels, setSelectedModels] = React.useState<SelectedModel[]>([]);
  const [search, setSearch] = React.useState('');
  const [mergeExisting, setMergeExisting] = React.useState(true);
  const [priority, setPriority] = React.useState(0);
  const [weight, setWeight] = React.useState(100);
  const [busy, setBusy] = React.useState(false);
  const [formError, setFormError] = React.useState<string | null>(null);
  const [result, setResult] = React.useState<PluginModelRouteImportResult | null>(null);

  const importableProviders = React.useMemo(
    () => providers.filter((provider) => provider.models.length > 0),
    [providers],
  );

  const providerById = React.useMemo(
    () => new Map(providers.map((provider) => [provider.id, provider])),
    [providers],
  );

  const currentProvider = importableProviders.find(
    (provider) => provider.id === selectedProviderId,
  ) ?? importableProviders[0] ?? null;

  React.useEffect(() => {
    if (!open) {
      initializedRef.current = false;
      return;
    }
    if (initializedRef.current) {
      return;
    }
    initializedRef.current = true;
    setSelectedProviderId(importableProviders[0]?.id ?? '');
    setSelectedModels([]);
    setSearch('');
    setMergeExisting(true);
    setPriority(0);
    setWeight(100);
    setBusy(false);
    setFormError(null);
    setResult(null);
  }, [importableProviders, open]);

  const filteredModels = React.useMemo(() => {
    const models = currentProvider?.models ?? [];
    const needle = search.trim().toLowerCase();
    if (!needle) {
      return models;
    }
    return models.filter((model) =>
      `${model.id} ${model.name}`.toLowerCase().includes(needle));
  }, [currentProvider?.models, search]);

  const isSelected = (providerId: string, modelId: string) => selectedModels.some(
    (selection) => selection.providerId === providerId && selection.modelId === modelId,
  );

  const toggleModel = (providerId: string, modelId: string, checked: boolean) => {
    setSelectedModels((current) => {
      const exists = current.some(
        (selection) => selection.providerId === providerId && selection.modelId === modelId,
      );
      if (checked) {
        return exists ? current : [...current, { providerId, modelId }];
      }
      return current.filter(
        (selection) => !(selection.providerId === providerId && selection.modelId === modelId),
      );
    });
  };

  const currentProviderModels = currentProvider?.models ?? [];
  const selectedInCurrentProvider = currentProvider
    ? currentProviderModels.filter(
      (model) => isSelected(currentProvider.id, model.id),
    ).length
    : 0;
  const allCurrentSelected = currentProviderModels.length > 0
    && selectedInCurrentProvider === currentProviderModels.length;
  const someCurrentSelected = selectedInCurrentProvider > 0 && !allCurrentSelected;

  const handleToggleAllCurrent = (checked: boolean) => {
    if (!currentProvider) {
      return;
    }
    setSelectedModels((current) => {
      const others = current.filter(
        (selection) => selection.providerId !== currentProvider.id,
      );
      if (!checked) {
        return others;
      }
      const merged = [...others];
      for (const model of currentProvider.models) {
        if (!merged.some(
          (selection) => selection.providerId === currentProvider.id
            && selection.modelId === model.id,
        )) {
          merged.push({ providerId: currentProvider.id, modelId: model.id });
        }
      }
      return merged;
    });
  };

  const handleImport = async () => {
    if (selectedModels.length === 0) {
      setFormError(t('plugins.routes.import.noneSelected'));
      return;
    }
    if (!Number.isFinite(weight) || weight < 1 || weight > 1000) {
      setFormError(t('plugins.routes.editor.weightRange'));
      return;
    }

    const items: PluginModelRouteImportItem[] = [];
    for (const selection of selectedModels) {
      const provider = providerById.get(selection.providerId);
      const model = provider?.models.find((entry) => entry.id === selection.modelId);
      if (!provider || !model) {
        continue;
      }
      const developer = inferImportedModelDeveloper({
        modelId: model.id,
        displayName: model.name,
        providerName: provider.name || provider.id,
      });
      items.push({
        modelId: model.id,
        displayName: model.name && model.name !== model.id ? model.name : undefined,
        developer,
        pluginSpec: provider.spec?.trim() || undefined,
        providerId: provider.id,
        targetModel: model.id,
        priority,
        weight,
      });
    }
    if (items.length === 0) {
      setFormError(t('plugins.routes.import.noneSelected'));
      return;
    }

    setBusy(true);
    setFormError(null);
    setResult(null);
    try {
      const imported = await importPluginModelRoutes(items, mergeExisting);
      setResult(imported);
      onImported(imported);
    } catch (error) {
      setFormError(
        t('plugins.routes.import.failed', { error: formatPluginError(error) }),
      );
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal
      open={open}
      title={t('plugins.routes.import.title')}
      centered
      width={STANDARD_FORM_MODAL_WIDTH}
      footer={null}
      onCancel={busy ? undefined : onClose}
      mask={{ closable: !busy }}
      rootClassName={styles.modalRoot}
    >
      <div className={modalStyles.content}>
        <div className={modalStyles.sectionCard}>
          <div className={styles.formFieldRow}>
            <span className={modalStyles.formLabel}>
              {t('plugins.routes.import.channel')}
            </span>
            <div className={modalStyles.formControl}>
              <Select<string>
                className={styles.selectWide}
                showSearch={{
                  filterOption: (inputValue, option) => {
                    const needle = inputValue.trim().toLowerCase();
                    if (!needle) {
                      return true;
                    }
                    const provider = providerById.get(String(option?.value ?? ''));
                    if (!provider) {
                      return String(option?.label ?? '').toLowerCase().includes(needle);
                    }
                    return [
                      provider.name,
                      provider.id,
                      ...normalizeChannelTags(provider.tags),
                    ].join(' ').toLowerCase().includes(needle);
                  },
                }}
                value={currentProvider?.id ?? undefined}
                options={importableProviders.map((provider) => ({
                  value: provider.id,
                  label: provider.name || provider.id,
                }))}
                placeholder={t('plugins.routes.import.channelPlaceholder')}
                onChange={setSelectedProviderId}
                optionRender={(option) => {
                  const provider = providerById.get(String(option.value));
                  if (!provider) {
                    return null;
                  }
                  const providerTags = normalizeChannelTags(provider.tags);
                  return (
                    <span className={styles.providerOption}>
                      <PluginIcon
                        icon={provider.icon}
                        name={provider.name || provider.id}
                        size={20}
                        monochrome
                      />
                      <span className={styles.providerOptionText}>
                        <span className={styles.providerOptionName}>
                          {provider.name || provider.id}
                        </span>
                        <span className={styles.providerOptionMeta}>
                          {t('plugins.routes.modelCount', {
                            count: provider.models.length,
                          })}
                        </span>
                        {providerTags.length > 0 ? (
                          <span className={styles.providerOptionTags}>
                            {providerTags.slice(0, 2).map((tag) => (
                              <span
                                key={tag}
                                className={styles.providerOptionTag}
                                title={tag}
                              >
                                {tag}
                              </span>
                            ))}
                            {providerTags.length > 2 ? (
                              <span
                                className={styles.providerOptionTagMore}
                                title={providerTags.slice(2).join(' · ')}
                              >
                                +{providerTags.length - 2}
                              </span>
                            ) : null}
                          </span>
                        ) : null}
                      </span>
                    </span>
                  );
                }}
              />
            </div>
          </div>

          <div className={styles.formFieldRow}>
            <span className={modalStyles.formLabel}>
              {t('plugins.routes.import.search')}
            </span>
            <div className={modalStyles.formControl}>
              <span className={modalStyles.sectionHint}>
                {t('plugins.routes.import.selectedCount', {
                  count: selectedModels.length,
                })}
              </span>
              <Input
                allowClear
                size="small"
                className={modalStyles.modelSearchInput}
                value={search}
                onChange={(event) => setSearch(event.target.value)}
                prefix={<Search size={13} aria-hidden="true" />}
                placeholder={t('plugins.routes.import.searchPlaceholder')}
                aria-label={t('plugins.routes.import.searchPlaceholder')}
              />
              {selectedModels.length > 0 ? (
                <button
                  type="button"
                  className={modalStyles.textButton}
                  onClick={() => setSelectedModels([])}
                >
                  {t('plugins.routes.import.clearSelection')}
                </button>
              ) : null}
            </div>
          </div>

          {!currentProvider ? (
            <div className={modalStyles.inlineEmpty}>
              <span>{t('plugins.routes.import.noProvidersTitle')}</span>
              <span>{t('plugins.routes.import.noProvidersDesc')}</span>
            </div>
          ) : currentProvider.models.length === 0 ? (
            <div className={modalStyles.inlineEmpty}>
              {t('plugins.routes.import.noModels')}
            </div>
          ) : (
            <div className={modalStyles.modelPicker}>
              <div className={modalStyles.modelPickerHeader}>
                <Checkbox
                  checked={allCurrentSelected}
                  indeterminate={someCurrentSelected}
                  onChange={(event) => handleToggleAllCurrent(event.target.checked)}
                >
                  {t('plugins.routes.import.selectAll')}
                </Checkbox>
              </div>
              <div className={modalStyles.modelPickerList}>
                {filteredModels.length === 0 ? (
                  <div className={modalStyles.inlineEmpty}>
                    {t('plugins.routes.import.filteredEmpty')}
                  </div>
                ) : filteredModels.map((model) => (
                  <Checkbox
                    key={model.id}
                    className={modalStyles.modelPickRow}
                    checked={isSelected(currentProvider.id, model.id)}
                    onChange={(event) =>
                      toggleModel(currentProvider.id, model.id, event.target.checked)}
                  >
                    <span className={modalStyles.modelPickBody}>
                      <span className={styles.importModelLine}>
                        <span className={modalStyles.modelPickId}>{model.id}</span>
                        {existingModelIds.has(model.id) ? (
                          <span className={styles.importExistingBadge}>
                            {t('plugins.routes.import.existingTag')}
                          </span>
                        ) : null}
                      </span>
                      {model.name && model.name !== model.id ? (
                        <span className={modalStyles.modelPickName}>{model.name}</span>
                      ) : null}
                    </span>
                  </Checkbox>
                ))}
              </div>
            </div>
          )}
        </div>

        <div className={modalStyles.sectionCard}>
          <div className={styles.formFieldRow}>
            <span className={modalStyles.formLabel}>
              {t('plugins.routes.import.options')}
            </span>
            <div className={modalStyles.formControl}>
              <Checkbox
                checked={mergeExisting}
                onChange={(event) => setMergeExisting(event.target.checked)}
              >
                {t('plugins.routes.import.mergeExisting')}
              </Checkbox>
              <span className={modalStyles.sectionHint}>
                {t('plugins.routes.import.mergeHint')}
              </span>
            </div>
          </div>

          <div className={styles.formFieldRow}>
            <span className={modalStyles.formLabel}>
              {t('plugins.routes.import.priority')}
            </span>
            <div className={modalStyles.formControl}>
              <InputNumber
                min={0}
                precision={0}
                value={priority}
                aria-label={t('plugins.routes.import.priority')}
                onChange={(value) => setPriority(
                  typeof value === 'number' ? value : 0,
                )}
                style={{ width: 132 }}
              />
            </div>
          </div>

          <div className={styles.formFieldRow}>
            <span className={modalStyles.formLabel}>
              {t('plugins.routes.import.weight')}
            </span>
            <div className={modalStyles.formControl}>
              <InputNumber
                min={1}
                max={1000}
                precision={0}
                value={weight}
                aria-label={t('plugins.routes.import.weight')}
                onChange={(value) => setWeight(
                  typeof value === 'number' ? value : 1,
                )}
                style={{ width: 132 }}
              />
            </div>
          </div>

          {result ? (
            <div className={modalStyles.noticeSuccess}>
              <CheckCircle2 size={15} aria-hidden="true" />
              <span>
                {t('plugins.routes.import.success', {
                  created: result.created,
                  updated: result.updated,
                  skipped: result.skipped,
                })}
              </span>
            </div>
          ) : null}

          {formError ? <div className={modalStyles.formError}>{formError}</div> : null}

          <div className={modalStyles.footerActions}>
            <button
              type="button"
              className={modalStyles.actionButton}
              disabled={busy}
              onClick={onClose}
            >
              {result ? t('plugins.routes.import.done') : t('common.cancel')}
            </button>
            {!result ? (
              <button
                type="button"
                className={`${modalStyles.actionButton} ${modalStyles.actionButtonPrimary}`}
                disabled={busy || selectedModels.length === 0 || !currentProvider}
                onClick={() => void handleImport()}
              >
                <CheckCircle2 size={15} aria-hidden="true" />
                <span>
                  {busy
                    ? t('plugins.routes.import.submitting')
                    : t('plugins.routes.import.submit', {
                      count: selectedModels.length,
                    })}
                </span>
              </button>
            ) : null}
          </div>
        </div>
      </div>
    </Modal>
  );
};

export default ImportChannelModelsModal;