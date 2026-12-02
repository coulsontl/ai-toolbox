import type { AgentProviderCardHandlers } from '../components/AgentProviderCard';
import type { useAgentProviderActions } from './useAgentProviderActions';
import type { useAgentModelManager } from './useAgentModelManager';

type ProviderActions = ReturnType<typeof useAgentProviderActions>;
type ModelManager = ReturnType<typeof useAgentModelManager>;

/**
 * Adapts the provider-action and model-manager hooks to the card mapping
 * layer's single callback object. Voiding promises here keeps the card free of
 * `void` noise while the hooks keep their own error handling.
 */
export function useAgentProviderCardHandlers(
  providerActions: ProviderActions,
  modelManager: ModelManager,
): AgentProviderCardHandlers {
  return {
    onEdit: providerActions.openEditModal,
    onCopy: providerActions.handleCopyProvider,
    onDelete: providerActions.handleDelete,
    onApply: (provider) => void providerActions.handleApply(provider),
    onUnapply: () => void providerActions.handleUnapply(),
    onToggleDisabled: (provider, enabled) =>
      void providerActions.handleToggleDisabled(provider, enabled),
    onSyncPluginModels: (provider) => void providerActions.handleSyncPluginModels(provider),
    onTestConnectivity: (provider) => void providerActions.handleTestConnectivity(provider),
    onFetchModels: modelManager.openFetchModels,
    onTestModels: modelManager.openModelTest,
    onAddModel: modelManager.openAddModelModal,
    onEditModel: modelManager.openEditModelModal,
    onCopyModel: modelManager.openCopyModelModal,
    onDeleteModel: (provider, modelId) =>
      void modelManager.handleDeleteAgentModel(provider, modelId),
    onDeleteLegacyModel: modelManager.handleDeleteLegacyModel,
    onSetPrimaryModel: modelManager.handleSetPrimaryModel,
    onReorderModels: (provider, orderedModelIds) =>
      void modelManager.handleReorderAgentModels(provider, orderedModelIds),
    onToggleModelSelection: (provider, modelId, selected) =>
      modelManager.handleToggleModelSelection(provider.id, modelId, selected),
    onToggleBatchDeleteMode: (provider) =>
      modelManager.toggleModelBatchDeleteMode(provider.id),
    onBatchDeleteModels: modelManager.handleBatchDeleteAgentModels,
  };
}
