import React from 'react';
import { App } from 'antd';
import { useTranslation } from 'react-i18next';
import type { FetchModelsApplyResult } from '@/components/common/FetchModelsModal/types';
import type { ModelFormValues } from '@/components/common/ModelFormModal';
import type { ProviderConnectivityInfo } from '@/features/coding/shared/providerConnectivity/ProviderConnectivityTestModal';
import type { AgentModel, AgentProvider } from '@/services/pluginAgentsApi';
import {
  agentModelToFormValues,
  buildAgentProviderConnectivityInfo,
  formValuesToAgentModel,
  mergeFetchedAgentModels,
} from '../utils/agentModelForm';

export interface AgentModelModalState {
  providerId: string;
  /** Editing this stored model id; absent for add/copy. */
  modelId?: string;
  /** Copy template: the "add" form opens with these values filled in. */
  prefill?: AgentModel;
}

export interface UseAgentModelManagerOptions {
  providers: AgentProvider[];
  /** Persists a model-list change through the atomic provider save. */
  updateProviderModels: (
    provider: AgentProvider,
    models: AgentModel[],
    defaultModel?: string,
  ) => Promise<AgentProvider>;
}

/**
 * Owns the `models.management === 'full'` model lifecycle and the two shared
 * dialogs (fetch / per-model connectivity). The page only renders the returned
 * modal state; discovery, selection and result UI stay shared.
 */
export function useAgentModelManager({
  providers,
  updateProviderModels,
}: UseAgentModelManagerOptions) {
  const { t } = useTranslation();
  const { message, modal } = App.useApp();

  const [modelModal, setModelModal] = React.useState<AgentModelModalState | null>(null);
  // Model fetch and connectivity open the shared dialogs, so this hook only
  // remembers which provider owns the open dialog; the dialog owns the rest.
  const [fetchModelsProviderId, setFetchModelsProviderId] = React.useState<string | null>(null);
  const [connectivityProviderId, setConnectivityProviderId] = React.useState<string | null>(null);
  // Batch delete is scoped to one provider at a time; selections live per
  // provider id so switching cards cannot carry a stale list across.
  const [modelSelectionProviderId, setModelSelectionProviderId] = React.useState<string | null>(null);
  const [selectedModelIdsByProvider, setSelectedModelIdsByProvider] = React.useState<
    Record<string, string[]>
  >({});

  const modelModalProvider = modelModal
    ? providers.find((provider) => provider.id === modelModal.providerId) ?? null
    : null;
  const modelModalInitialValues = React.useMemo<Partial<ModelFormValues> | undefined>(() => {
    if (modelModal?.modelId) {
      const model = modelModalProvider?.models.find((entry) => entry.id === modelModal.modelId);
      return model ? agentModelToFormValues(model) : undefined;
    }
    return modelModal?.prefill ? agentModelToFormValues(modelModal.prefill) : undefined;
  }, [modelModal, modelModalProvider]);
  const fetchModelsProvider = fetchModelsProviderId
    ? providers.find((provider) => provider.id === fetchModelsProviderId) ?? null
    : null;
  const connectivityProvider = connectivityProviderId
    ? providers.find((provider) => provider.id === connectivityProviderId) ?? null
    : null;
  const connectivityInfo = React.useMemo<ProviderConnectivityInfo | null>(
    () => (connectivityProvider
      ? buildAgentProviderConnectivityInfo(connectivityProvider)
      : null),
    [connectivityProvider],
  );

  const openAddModelModal = (provider: AgentProvider) => {
    setModelModal({ providerId: provider.id });
  };

  const openEditModelModal = (provider: AgentProvider, modelId: string) => {
    setModelModal({ providerId: provider.id, modelId });
  };

  /** Copy opens the "add" form pre-filled so the user must pick a new id. */
  const openCopyModelModal = (provider: AgentProvider, modelId: string) => {
    const model = provider.models.find((entry) => entry.id === modelId);
    if (!model) {
      return;
    }
    setModelModal({
      providerId: provider.id,
      prefill: {
        ...model,
        id: `${model.id}-copy`,
        name: `${model.name} copy`,
      },
    });
  };

  const handleSaveAgentModel = async (values: ModelFormValues) => {
    if (!modelModal) {
      return;
    }
    const provider = providers.find((entry) => entry.id === modelModal.providerId);
    if (!provider) {
      return;
    }
    const savedModel = formValuesToAgentModel(values);
    const editingId = modelModal.modelId;
    // The form requires an id but accepts whitespace; the backend silently
    // drops empty-id models, which would look like a save that did nothing.
    if (!savedModel.id) {
      message.error(t('agentCli.modelIdRequired'));
      return;
    }
    // ModelFormModal already blocks this for the add form; the guard also
    // covers an edit whose id collides after the list changed behind the modal.
    if (provider.models.some((model) => model.id === savedModel.id && model.id !== editingId)) {
      message.error(t('agentCli.modelIdExists'));
      return;
    }
    const nextModels = editingId
      ? provider.models.map((model) => (model.id === editingId ? savedModel : model))
      : [...provider.models, savedModel];
    const nextDefaultModel = editingId && provider.defaultModel === editingId
      ? savedModel.id
      : provider.defaultModel || savedModel.id;
    try {
      await updateProviderModels(provider, nextModels, nextDefaultModel);
      message.success(t('agentCli.saved'));
      setModelModal(null);
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    }
  };

  const handleDeleteAgentModel = async (provider: AgentProvider, modelId: string) => {
    // Confirmation comes from the shared ModelItem's Popconfirm.
    const nextModels = provider.models.filter((model) => model.id !== modelId);
    const nextDefaultModel = provider.defaultModel === modelId
      ? nextModels[0]?.id ?? ''
      : provider.defaultModel;
    try {
      await updateProviderModels(provider, nextModels, nextDefaultModel);
      message.success(t('agentCli.deleted'));
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    }
  };

  /** Legacy `provider` tier: the row action rewrites the list without a toast. */
  const handleDeleteLegacyModel = (provider: AgentProvider, modelId: string) => {
    const nextModels = provider.models.filter((model) => model.id !== modelId);
    const nextDefaultModel = provider.defaultModel === modelId
      ? nextModels[0]?.id ?? ''
      : provider.defaultModel;
    void updateProviderModels(provider, nextModels, nextDefaultModel).catch((error: unknown) => {
      message.error(error instanceof Error ? error.message : String(error));
    });
  };

  const handleSetPrimaryModel = (provider: AgentProvider, modelId: string) => {
    void updateProviderModels(provider, provider.models, modelId).catch((error: unknown) => {
      message.error(error instanceof Error ? error.message : String(error));
    });
  };

  const handleReorderAgentModels = async (
    provider: AgentProvider,
    orderedModelIds: string[],
  ) => {
    const byId = new Map(provider.models.map((model) => [model.id, model]));
    const nextModels = orderedModelIds
      .map((id) => byId.get(id))
      .filter((model): model is AgentModel => Boolean(model));
    if (nextModels.length !== provider.models.length) {
      return;
    }
    try {
      await updateProviderModels(provider, nextModels, provider.defaultModel);
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    }
  };

  const handleToggleModelSelection = (providerId: string, modelId: string, selected: boolean) => {
    setSelectedModelIdsByProvider((previous) => {
      const current = previous[providerId] ?? [];
      if (!selected) {
        return { ...previous, [providerId]: current.filter((id) => id !== modelId) };
      }
      return current.includes(modelId)
        ? previous
        : { ...previous, [providerId]: [...current, modelId] };
    });
  };

  const clearModelSelection = (providerId: string) => {
    setSelectedModelIdsByProvider((previous) => {
      if (!(providerId in previous)) {
        return previous;
      }
      const next = { ...previous };
      delete next[providerId];
      return next;
    });
  };

  const toggleModelBatchDeleteMode = (providerId: string) => {
    const next = modelSelectionProviderId === providerId ? null : providerId;
    // Leaving a provider's selection mode drops its ticks; switching to another
    // provider must drop the previous one's too, or re-entering silently
    // pre-selects models from an earlier session.
    if (modelSelectionProviderId && modelSelectionProviderId !== providerId) {
      clearModelSelection(modelSelectionProviderId);
    }
    if (next === null) {
      clearModelSelection(providerId);
    }
    setModelSelectionProviderId(next);
  };

  const handleBatchDeleteAgentModels = (provider: AgentProvider) => {
    const selected = selectedModelIdsByProvider[provider.id] ?? [];
    if (selected.length === 0) {
      return;
    }
    modal.confirm({
      title: t('common.model.batchDeleteConfirmTitle'),
      content: t('common.model.batchDeleteConfirmContent', { count: selected.length }),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        const selectedSet = new Set(selected);
        const nextModels = provider.models.filter((model) => !selectedSet.has(model.id));
        const nextDefaultModel = selectedSet.has(provider.defaultModel)
          ? nextModels[0]?.id ?? ''
          : provider.defaultModel;
        try {
          await updateProviderModels(provider, nextModels, nextDefaultModel);
          message.success(t('agentCli.deleted'));
        } catch (error) {
          message.error(error instanceof Error ? error.message : String(error));
        } finally {
          setModelSelectionProviderId(null);
          clearModelSelection(provider.id);
        }
      },
    });
  };

  /** "获取模型" opens the shared selection dialog instead of replacing the list. */
  const openFetchModels = (provider: AgentProvider) => {
    setFetchModelsProviderId(provider.id);
  };

  /**
   * Apply the shared `FetchModelsModal` result.
   *
   * The dialog owns discovery and selection; this hook only merges the chosen
   * rows into the agent provider. Existing rows keep their edits and manual
   * order; removed rows honor the dialog's "remove missing models" opt-in.
   */
  const handleFetchModelsApply = async (result: FetchModelsApplyResult) => {
    const provider = fetchModelsProvider;
    if (!provider) {
      return;
    }
    if (result.selectedModels.length === 0 && result.removedModelIds.length === 0) {
      setFetchModelsProviderId(null);
      return;
    }
    const nextModels = mergeFetchedAgentModels(
      provider.models,
      result.selectedModels,
      result.removedModelIds,
      provider.apiFormat,
    );
    const removedIds = new Set(result.removedModelIds);
    const keptCount = provider.models.filter((model) => !removedIds.has(model.id)).length;
    const addedCount = Math.max(0, nextModels.length - keptCount);
    const nextDefaultModel = nextModels.some((model) => model.id === provider.defaultModel)
      ? provider.defaultModel
      : nextModels[0]?.id ?? '';
    try {
      await updateProviderModels(provider, nextModels, nextDefaultModel);
      setFetchModelsProviderId(null);
      message.success(
        addedCount > 0
          ? t('agentCli.fetchSuccess', { count: addedCount })
          : t('common.success'),
      );
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    }
  };

  /** "模型测试" opens the shared per-model connectivity dialog. */
  const openModelTest = (provider: AgentProvider) => {
    if (provider.models.length === 0) {
      message.warning(t('common.modelMissing'));
      return;
    }
    setConnectivityProviderId(provider.id);
  };

  /**
   * Remove the failed models the shared connectivity dialog selected.
   *
   * The dialog already asked for confirmation; errors propagate so it can show
   * its own failure state.
   */
  const handleRemoveConnectivityModels = async (modelIds: string[]) => {
    const provider = connectivityProvider;
    if (!provider || modelIds.length === 0) {
      return;
    }
    const removedIds = new Set(modelIds);
    const nextModels = provider.models.filter((model) => !removedIds.has(model.id));
    const nextDefaultModel = removedIds.has(provider.defaultModel)
      ? nextModels[0]?.id ?? ''
      : provider.defaultModel;
    await updateProviderModels(provider, nextModels, nextDefaultModel);
  };

  return {
    modelModal,
    modelModalProvider,
    modelModalInitialValues,
    closeModelModal: () => setModelModal(null),
    openAddModelModal,
    openEditModelModal,
    openCopyModelModal,
    handleSaveAgentModel,
    handleDeleteAgentModel,
    handleDeleteLegacyModel,
    handleSetPrimaryModel,
    handleReorderAgentModels,
    handleToggleModelSelection,
    toggleModelBatchDeleteMode,
    handleBatchDeleteAgentModels,
    modelSelectionProviderId,
    selectedModelIdsByProvider,
    fetchModelsProvider,
    openFetchModels,
    closeFetchModels: () => setFetchModelsProviderId(null),
    handleFetchModelsApply,
    connectivityInfo,
    openModelTest,
    closeModelTest: () => setConnectivityProviderId(null),
    handleRemoveConnectivityModels,
  };
}
