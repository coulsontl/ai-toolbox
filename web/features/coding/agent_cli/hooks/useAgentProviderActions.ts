import React from 'react';
import { App } from '@/ui';
import { useTranslation } from 'react-i18next';
import {
  applyAgentProvider,
  deleteAgentProvider,
  restoreAgentDirect,
  saveAgentProvider,
  setAgentProviderDisabled,
  testAgentProviderConnectivity,
  type AgentModel,
  type AgentProvider,
  type AgentProviderInput,
  type AgentTakeoverStatus,
} from '@/services/pluginAgentsApi';
import { syncPluginCliProviderModels } from '@/services/pluginsApi';
import type { AgentProviderFormValues } from '../components/AgentProviderFormModal';
import { parseModelIds } from '../utils/agentProviderForm';

export interface ProviderModalState {
  provider?: AgentProvider;
  /** The dialog is creating a copy; the source row must not be updated. */
  isCopy?: boolean;
}

export interface UseAgentProviderActionsOptions {
  agentId: string;
  localizedName: string;
  providers: AgentProvider[];
  setStatus: React.Dispatch<React.SetStateAction<AgentTakeoverStatus | null>>;
  loadAll: (silent?: boolean) => Promise<void>;
  /** `models.management === 'full'`: the dialog does not own the model list. */
  modelManagement: boolean;
  /**
   * Runs after a config write succeeded (provider apply, official restore, or
   * an atomic save that re-engaged the takeover). It never blocks or fails the
   * caller's success path; the callback reports its own outcome.
   */
  onAfterConfigApplied?: () => Promise<void> | void;
}

/**
 * Provider-level writes and actions for the plugin agent page.
 *
 * Every save goes through `plugins_cli_provider_save`, whose backend handles
 * the unapply → write → re-apply orchestration atomically when the effective
 * default model changes. The page never sequences those commands itself.
 */
export function useAgentProviderActions({
  agentId,
  localizedName,
  providers,
  setStatus,
  loadAll,
  modelManagement,
  onAfterConfigApplied,
}: UseAgentProviderActionsOptions) {
  const { t } = useTranslation();
  const { message, modal } = App.useApp();

  const [providerModal, setProviderModal] = React.useState<ProviderModalState | null>(null);
  /** Test/sync work on one card; it must not spin the apply button. */
  const [busyProviderId, setBusyProviderId] = React.useState<string | null>(null);
  /** Apply/unapply are exclusive: they rewrite the same agent config file. */
  const [applyingProviderId, setApplyingProviderId] = React.useState<string | null>(null);
  const [unapplyBusy, setUnapplyBusy] = React.useState(false);
  const [batchTestingProviders, setBatchTestingProviders] = React.useState(false);
  const takeoverBusy = applyingProviderId !== null || unapplyBusy;

  const openCreateModal = () => {
    setProviderModal({});
  };

  const openEditModal = (provider: AgentProvider) => {
    setProviderModal({ provider });
  };

  /**
   * Copy opens the same form as "add", pre-filled with the source row. The
   * synthesized id is only a form key: the row is submitted as a create, so
   * the backend assigns a real id and the copy never inherits `isApplied`.
   */
  const handleCopyProvider = (provider: AgentProvider) => {
    setProviderModal({
      provider: {
        ...provider,
        id: `${provider.id}_copy`,
        name: `${provider.name}_copy`,
      },
      isCopy: true,
    });
  };

  const handleSubmitProvider = async (values: AgentProviderFormValues) => {
    if (!providerModal) {
      return;
    }
    const source = providerModal.provider;
    // A copy is a create: it must not update the row it was cloned from (whose
    // id was only borrowed to key the form).
    const existing = providerModal.isCopy ? undefined : source;
    // The dialog was opened with a snapshot. A model fetch/sync (or a sibling
    // page sharing the same provider scope) may have rewritten the row while
    // it was open, so an edit must merge into the row as it is now — not
    // overwrite it with the snapshot taken at open time.
    const latestProvider = existing
      ? providers.find((provider) => provider.id === existing.id) ?? existing
      : undefined;
    // With `models.management = "full"` the dialog does not own the model list:
    // preserve what the card section stored instead of sending a stale copy.
    // A brand-new provider has no stored row yet, so it takes the preset models
    // the dialog staged from the selected built-in channel.
    const ids = modelManagement ? [] : parseModelIds(values.modelIds);
    const isCreate = !existing && !source;
    const input: AgentProviderInput = {
      name: values.name.trim(),
      baseUrl: values.baseUrl.trim(),
      apiKey: values.apiKey.trim(),
      apiFormat: values.apiFormat,
      defaultModel: modelManagement
        ? (isCreate
            ? values.presetDefaultModel ?? ''
            : latestProvider?.defaultModel ?? source?.defaultModel ?? '')
        : values.defaultModel ?? ids[0] ?? '',
      models: modelManagement
        ? (isCreate
            ? values.presetModels ?? []
            : latestProvider?.models ?? source?.models ?? [])
        : ids.map<AgentModel>((id) => {
          // Reuse the stored metadata of an id the provider already had; a
          // newly typed id gets the same defaults the backend would apply.
          const known = (latestProvider ?? source)?.models.find((model) => model.id === id);
          return known ?? {
            id,
            name: id,
            maxContextTokens: null,
            maxOutputTokens: null,
            supportsImages: false,
            supportsThinking: false,
            reasoningEfforts: [],
            defaultEffort: null,
          };
        }),
      notes: values.notes ?? '',
      // The dialog merges its gateway fields into the source `meta`. Passing
      // `{}` when every gateway section was cleared tells the backend to wipe
      // the stored meta, while omitting `meta` (model saves) preserves it.
      meta: values.meta ?? {},
    };
    try {
      const result = await saveAgentProvider(agentId, existing?.id ?? null, input);
      if (result.status) {
        setStatus(result.status);
      }
      message.success(
        result.reengaged
          ? t('agentCli.reappliedNotice', { tool: localizedName })
          : t('agentCli.saved'),
      );
      setProviderModal(null);
      await loadAll(true);
      if (result.reengaged) {
        // The re-takeover rewrote the CLI config; a running process may still
        // hold the previous one, so run the same post-apply probe as an apply.
        void onAfterConfigApplied?.();
      }
    } catch (error) {
      // The dialog stays open (the page keeps `providerModal`); the user can
      // fix the input and retry. The row keeps whatever the write stored and
      // the backend re-engaged the takeover if needed, so the list must be
      // refreshed.
      message.error(error instanceof Error ? error.message : String(error));
      await loadAll(true);
    }
  };

  /**
   * Persist a model-list change through the same atomic save as the provider
   * dialog.
   *
   * `notes` and `meta` are deliberately absent: the backend treats a missing
   * value as "keep the stored one", so model saves, model fetches and plugin
   * syncs cannot wipe a note or gateway settings edited in the dialog.
   */
  const updateProviderModels = async (
    provider: AgentProvider,
    models: AgentModel[],
    defaultModel?: string,
  ): Promise<AgentProvider> => {
    try {
      const result = await saveAgentProvider(agentId, provider.id, {
        name: provider.name,
        baseUrl: provider.baseUrl,
        apiKey: provider.apiKey,
        apiFormat: provider.apiFormat,
        defaultModel: defaultModel ?? provider.defaultModel,
        models,
      });
      if (result.status) {
        setStatus(result.status);
      }
      // A model edit that changes the effective default re-takes over the CLI;
      // say so even though the caller also reports its own save result.
      if (result.reengaged) {
        message.success(t('agentCli.reappliedNotice', { tool: localizedName }));
      }
      return result.provider;
    } finally {
      await loadAll(true);
    }
  };

  type ApplyNoticeKey =
    | 'agentCli.appliedDirectNotice'
    | 'agentCli.appliedNotice'
    | 'gateway.proxy.notice.enabled'
    | 'gateway.proxy.notice.switched'
    | 'gateway.proxy.notice.restored';

  /**
   * One apply path for every card action. `useGateway` decides whether the
   * backend writes the gateway address (`true`) or the provider's own endpoint
   * (`false`); `noticeKey` is the only per-action difference, because "apply
   * directly", "apply with proxy", "engage proxy", "switch proxy" and "restore
   * direct" are the same write with different intents.
   */
  const runProviderApply = async (
    provider: AgentProvider,
    useGateway: boolean,
    noticeKey: ApplyNoticeKey,
  ) => {
    setApplyingProviderId(provider.id);
    try {
      const next = await applyAgentProvider(agentId, provider.id, useGateway);
      setStatus(next);
      message.success(t(noticeKey, { tool: localizedName }));
      await loadAll(true);
      void onAfterConfigApplied?.();
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    } finally {
      setApplyingProviderId(null);
    }
  };

  /** Direct apply: only offered when the provider's protocol matches the CLI. */
  const handleApplyDirect = (provider: AgentProvider) =>
    runProviderApply(provider, false, 'agentCli.appliedDirectNotice');

  /** Apply a provider that has to be routed through the local gateway. */
  const handleApplyWithProxy = (provider: AgentProvider) =>
    runProviderApply(provider, true, 'agentCli.appliedNotice');

  /** Move an already-applied direct provider onto the gateway. */
  const handleEngageProxy = (provider: AgentProvider) =>
    runProviderApply(provider, true, 'gateway.proxy.notice.enabled');

  /** Switch the gateway's primary provider to another row. */
  const handleSwitchProxy = (provider: AgentProvider) =>
    runProviderApply(provider, true, 'gateway.proxy.notice.switched');

  /** Leave the gateway and apply the same provider's endpoint directly. */
  const handleRestoreDirectProvider = (provider: AgentProvider) =>
    runProviderApply(provider, false, 'gateway.proxy.notice.restored');

  /**
   * Switch the CLI back to its official configuration. This is the managed
   * official-account card's card-level action; it restores the original config
   * the takeover backed up, so it is the way out when no third-party provider
   * can be applied directly.
   */
  const handleApplyOfficial = async () => {
    setUnapplyBusy(true);
    try {
      const next = await restoreAgentDirect(agentId);
      setStatus(next);
      message.success(t('agentCli.unappliedNotice', { tool: localizedName }));
      await loadAll(true);
      void onAfterConfigApplied?.();
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    } finally {
      setUnapplyBusy(false);
    }
  };

  const handleDelete = (provider: AgentProvider) => {
    modal.confirm({
      title: t('agentCli.deleteTitle'),
      content: t('agentCli.deleteConfirm', { name: provider.name }),
      okText: t('common.confirm'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          await deleteAgentProvider(agentId, provider.id);
          message.success(t('agentCli.deleted'));
          await loadAll(true);
        } catch (error) {
          message.error(error instanceof Error ? error.message : String(error));
        }
      },
    });
  };

  const handleSyncPluginModels = async (provider: AgentProvider) => {
    if (!provider.pluginProviderId) {
      return;
    }
    setBusyProviderId(provider.id);
    try {
      const result = await syncPluginCliProviderModels(
        `agent:${agentId}`,
        provider.id,
        provider.pluginProviderId,
      );
      message.success(
        t('agentCli.syncResult', { count: result.modelCount, added: result.added }),
      );
      await loadAll(true);
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyProviderId(null);
    }
  };

  /** Direct single-model probe used by the provider card. */
  const handleTestConnectivity = async (provider: AgentProvider) => {
    setBusyProviderId(provider.id);
    try {
      const result = await testAgentProviderConnectivity(agentId, {
        providerId: provider.id,
      });
      if (result.ok) {
        message.success(t('agentCli.testOk', { ms: result.latencyMs }));
      } else {
        message.error(t('agentCli.testFailed', { message: result.message }));
      }
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyProviderId(null);
    }
  };

  const handleBatchTestProviders = async () => {
    const targets = providers.filter((provider) => !provider.isDisabled);
    if (targets.length === 0) {
      return;
    }
    setBatchTestingProviders(true);
    let succeeded = 0;
    let failed = 0;
    try {
      let cursor = 0;
      // Three concurrent probes keep a long provider list responsive without
      // opening one upstream connection per row.
      const worker = async () => {
        while (cursor < targets.length) {
          const provider = targets[cursor];
          cursor += 1;
          if (!provider) {
            return;
          }
          try {
            const result = await testAgentProviderConnectivity(agentId, {
              providerId: provider.id,
            });
            if (result.ok) {
              succeeded += 1;
            } else {
              failed += 1;
            }
          } catch {
            failed += 1;
          }
        }
      };
      await Promise.all(
        Array.from({ length: Math.min(3, targets.length) }, () => worker()),
      );
      const summary = t('agentCli.batchTestSummary', { success: succeeded, failed });
      if (failed > 0) {
        message.warning(summary);
      } else {
        message.success(summary);
      }
    } finally {
      setBatchTestingProviders(false);
    }
  };

  const handleToggleDisabled = async (provider: AgentProvider, enabled: boolean) => {
    try {
      await setAgentProviderDisabled(agentId, provider.id, !enabled);
      await loadAll(true);
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    }
  };

  return {
    providerModal,
    closeProviderModal: () => setProviderModal(null),
    openCreateModal,
    openEditModal,
    handleCopyProvider,
    handleSubmitProvider,
    busyProviderId,
    applyingProviderId,
    takeoverBusy,
    unapplyBusy,
    batchTestingProviders,
    updateProviderModels,
    handleApplyDirect,
    handleApplyWithProxy,
    handleEngageProxy,
    handleSwitchProxy,
    handleRestoreDirectProvider,
    handleApplyOfficial,
    handleDelete,
    handleSyncPluginModels,
    handleTestConnectivity,
    handleBatchTestProviders,
    handleToggleDisabled,
  };
}
