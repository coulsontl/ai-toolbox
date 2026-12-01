import React from 'react';
import {
  Alert,
  App,
  Button,
  Card,
  Space,
  Spin,
  Tag,
  Typography,
} from 'antd';
import {
  ApiOutlined,
  CopyOutlined,
  DatabaseOutlined,
  DeleteOutlined,
  EditOutlined,
  FileTextOutlined,
  MessageOutlined,
  PlusOutlined,
  SyncOutlined,
  ThunderboltOutlined,
  WarningOutlined,
} from '@ant-design/icons';
import {
  DndContext,
  closestCenter,
  KeyboardSensor,
  PointerSensor,
  useSensor,
  useSensors,
  type DragEndEvent,
} from '@dnd-kit/core';
import {
  SortableContext,
  sortableKeyboardCoordinates,
  rectSortingStrategy,
  verticalListSortingStrategy,
  arrayMove,
} from '@dnd-kit/sortable';
import { restrictToVerticalAxis, restrictToWindowEdges } from '@dnd-kit/modifiers';
import { revealItemInDir } from '@tauri-apps/plugin-opener';
import { useLocation } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import { listInstalledPlugins, listPluginPanels } from '@/services';
import {
  applyAgentProvider,
  createAgentProvider,
  deleteAgentProvider,
  diagnoseAgent,
  getAgentOfficialAccountsStatus,
  getAgentTakeoverStatus,
  listAgentProviders,
  listPluginAgents,
  previewAgentConfig,
  reorderAgentProviders,
  restoreAgentDirect,
  setAgentProviderDisabled,
  setPluginAgentOfficialAccountIndex,
  testAgentProviderConnectivity,
  updateAgentProvider,
  type AgentCliInfo,
  type AgentConfigPreview,
  type AgentDiagnosticNotice,
  type AgentLocalizedText,
  type AgentModel,
  type AgentOfficialAccountsStatus,
  type AgentProvider,
  type AgentProviderInput,
  type AgentTakeoverStatus,
} from '@/services/pluginAgentsApi';
import { syncPluginCliProviderModels } from '@/services/pluginsApi';
import {
  applyAntigravityOfficialAccount,
  copyAntigravityOfficialAccountToken,
  deleteAntigravityOfficialAccount,
  getAntigravityOfficialProvider,
  listAntigravityOfficialAccounts,
  refreshAntigravityOfficialAccountLimits,
  saveAntigravityOfficialLocalAccount,
  startAntigravityOfficialAccountOauth,
} from '@/services/antigravityApi';
import type { AntigravityOfficialAccount, AntigravityProvider } from '@/types/antigravity';
import AgentConfigPreviewModal from '@/features/coding/agent_cli/components/AgentConfigPreviewModal';
import AgentCommonConfigModal from '@/features/coding/agent_cli/components/AgentCommonConfigModal';
import AgentOfficialAccountCard from '@/features/coding/agent_cli/components/AgentOfficialAccountCard';
import AgentOfficialAccountDetailsModal from '@/features/coding/agent_cli/components/AgentOfficialAccountDetailsModal';
import AgentProviderFormModal from '@/features/coding/agent_cli/components/AgentProviderFormModal';
import type { AgentProviderFormValues } from '@/features/coding/agent_cli/components/AgentProviderFormModal';
import FetchModelsModal from '@/components/common/FetchModelsModal';
import type { FetchModelsApplyResult } from '@/components/common/FetchModelsModal/types';
import ModelFormModal from '@/components/common/ModelFormModal';
import type { ModelFormCapability, ModelFormValues } from '@/components/common/ModelFormModal';
import ProviderConnectivityTestModal, {
  type ProviderConnectivityInfo,
} from '@/features/coding/shared/providerConnectivity/ProviderConnectivityTestModal';
import SectionSidebarLayout from '@/components/layout/SectionSidebarLayout/SectionSidebarLayout';
import SidebarSettingsModal from '@/components/common/SidebarSettingsModal';
import CodingPageHeader from '@/features/coding/shared/CodingPageHeader';
import ProviderListSection from '@/features/coding/shared/ProviderListSection';
import {
  filterProviderItems,
  PROVIDER_SORT_MODES_BASIC,
  sortProviderItems,
  useProviderBatchSelection,
  type ProviderSortMode,
} from '@/features/coding/shared/providerList';
import {
  useProviderListViewPrefs,
  type ProviderViewMode,
} from '@/features/coding/shared/providerList/useProviderListViewPrefs';
import {
  ProviderCardGrid,
  ProviderCompactCard,
  type ProviderDetailSection,
} from '@/features/coding/shared/providerCardView';
import {
  ClaudeStyleCard,
  CodexStyleCard,
  OpenCodeStyleCard,
  type ProviderCardActions,
  type ProviderCardMetaEntry,
  type ProviderCardModel,
  type ProviderCardModels,
  type ProviderCardState,
} from '@/features/coding/shared/providerCardVariants';
import { renderProviderPrimaryAction } from '@/features/coding/shared/providerCardVariants/providerCardActions';
import ProviderModelSection from '@/features/coding/shared/providerCardVariants/ProviderModelSection';
import ProviderNameLink from '@/components/common/ProviderNameLink';
import PluginPanelSlot from '@/features/coding/plugins/components/PluginPanelSlot';
import { usePluginBridgeTheme } from '@/features/coding/plugins/utils/pluginPageTheme';
import {
  OfficialAccountsSection,
  type OfficialAccountPendingAction,
  type OfficialAccountRowView,
} from '@/features/coding/shared/officialAccounts';
import {
  SessionManagerPanel,
  isSessionTool,
} from '@/features/coding/shared/sessionManager';
import { GlobalPromptSettings } from '@/features/coding/shared/prompt';
import { createAgentPromptApi } from '@/services/agentPromptApi';
import { useSettingsStore } from '@/stores/settingsStore';
import {
  agentConnectivityNpmType,
  agentModelNpmType,
  agentModelToFormValues,
  buildAgentProviderConnectivityInfo,
  formValuesToAgentModel,
  mergeFetchedAgentModels,
} from '../utils/agentModelForm';
import { parseModelIds } from '../utils/agentProviderForm';
import { resolveAgentId } from '../utils/agentRoute';

const { Text } = Typography;

/**
 * Agent models only expose these two capabilities; the other two checkboxes
 * describe fields the runtime does not store.
 */
const AGENT_MODEL_CAPABILITIES: ModelFormCapability[] = ['reasoning', 'attachment'];

interface ProviderModalState {
  provider?: AgentProvider;
  /** The dialog is creating a copy; the source row must not be updated. */
  isCopy?: boolean;
}

interface AgentModelModalState {
  providerId: string;
  /** Editing this stored model id; absent for add/copy. */
  modelId?: string;
  /** Copy template: the "add" form opens with these values filled in. */
  prefill?: AgentModel;
}

/**
 * One cell of the provider collection: an official-account card is listed with
 * the providers but is not a provider — it never joins batch operations. In
 * `managed` mode the card is sortable (it persists its slot via
 * `officialAccountIndex`); the older `detect` card stays a read-only member.
 */
type AgentProviderListItem =
  | { kind: 'official' }
  | { kind: 'detect-official' }
  | { kind: 'provider'; provider: AgentProvider };

/**
 * Sortable id of the managed official-account card.
 *
 * The card is not a provider row, so it has no id of its own to sort by; this
 * sentinel stands in for it in the one ordering that mixes the two.
 */
const OFFICIAL_ACCOUNT_CARD_ID = 'agent-official-account';

/** `managed` accounts currently reuse the native Antigravity account storage. */
function isManagedAntigravityAgent(target: AgentCliInfo | null): boolean {
  const officialAccounts = target?.capabilities?.officialAccounts;
  return officialAccounts?.mode === 'managed' && officialAccounts.tool === 'antigravity';
}

function localizedNoticeText(
  value: AgentLocalizedText | null | undefined,
  language: string,
): string {
  if (!value) {
    return '';
  }
  if (typeof value === 'string') {
    return value;
  }
  const preferred = language.toLowerCase().startsWith('zh') ? value.zh : value.en;
  return preferred ?? value.zh ?? value.en ?? '';
}

const PluginCliPage: React.FC = () => {
  const { t, i18n } = useTranslation();
  const location = useLocation();
  const { message, modal } = App.useApp();
  // KeepAlive keeps this component mounted while another tab is active, and
  // `useLocation()` then reports the *other* route (`/coding/antigravity`, …),
  // which parses to an empty id. `resolveAgentId` falls back to the last plugin
  // route so the hidden page's agent-scoped services (prompt presets, model
  // prefs) stay on the same agent instead of calling commands with `agent:`
  // and firing a global "operation failed" toast from the inactive page.
  const lastAgentIdRef = React.useRef('');
  const agentId = resolveAgentId(location.pathname, lastAgentIdRef.current);
  if (agentId) {
    lastAgentIdRef.current = agentId;
  }
  const promptService = React.useMemo(() => createAgentPromptApi(agentId), [agentId]);

  const [agent, setAgent] = React.useState<AgentCliInfo | null>(null);
  // The apply/re-apply success toasts must mention the restart requirement,
  // and they are defined in the render body before the display-name section,
  // so resolve the name once next to the agent state it depends on.
  const localizedName = agent
    ? localizedNoticeText(agent.nameI18n, i18n.language) || agent.name
    : '';
  const [providers, setProviders] = React.useState<AgentProvider[]>([]);
  const [status, setStatus] = React.useState<AgentTakeoverStatus | null>(null);
  const [diagnostics, setDiagnostics] = React.useState<AgentDiagnosticNotice[]>([]);
  const [officialStatus, setOfficialStatus] = React.useState<AgentOfficialAccountsStatus | null>(null);
  const [officialError, setOfficialError] = React.useState('');
  const [officialBusy, setOfficialBusy] = React.useState(false);
  const [officialCollapsed, setOfficialCollapsed] = React.useState(false);
  // ---- Managed official accounts (native Antigravity account storage) ----
  const [officialProvider, setOfficialProvider] = React.useState<AntigravityProvider | null>(null);
  const [officialAccounts, setOfficialAccounts] = React.useState<AntigravityOfficialAccount[]>([]);
  const [officialAccountsError, setOfficialAccountsError] = React.useState('');
  const [officialAccountsLoading, setOfficialAccountsLoading] = React.useState(false);
  const [officialPending, setOfficialPending] = React.useState<OfficialAccountPendingAction | null>(null);
  const [officialOauthPending, setOfficialOauthPending] = React.useState(false);
  const [officialDetails, setOfficialDetails] = React.useState<AntigravityOfficialAccount | null>(null);
  /** Provider cards above the official-account card; UI state, not the agent's. */
  const [officialAccountIndex, setOfficialAccountIndex] = React.useState(0);
  const [commonConfigOpen, setCommonConfigOpen] = React.useState(false);
  const [settingsModalOpen, setSettingsModalOpen] = React.useState(false);
  const { sidebarHiddenByPage, setSidebarHidden } = useSettingsStore();
  // One generic page serves every plugin agent, so they share the same
  // sidebar-visibility preference (key `agent_cli`).
  const sidebarHidden = sidebarHiddenByPage.agent_cli;
  const [previewOpen, setPreviewOpen] = React.useState(false);
  const [previewFiles, setPreviewFiles] = React.useState<AgentConfigPreview[]>([]);
  const [previewBusy, setPreviewBusy] = React.useState(false);
  const [loading, setLoading] = React.useState(true);
  const [loadError, setLoadError] = React.useState('');
  const [busyProviderId, setBusyProviderId] = React.useState<string | null>(null);
  const [unapplyBusy, setUnapplyBusy] = React.useState(false);
  const [providerModal, setProviderModal] = React.useState<ProviderModalState | null>(null);
  const [modelModal, setModelModal] = React.useState<AgentModelModalState | null>(null);
  // Model fetch and connectivity open the shared dialogs, so the page only
  // remembers which provider owns the open dialog; the dialog owns the rest.
  const [fetchModelsProviderId, setFetchModelsProviderId] = React.useState<string | null>(null);
  const [connectivityProviderId, setConnectivityProviderId] = React.useState<string | null>(null);
  // Batch delete is scoped to one provider at a time; selections live per
  // provider id so switching cards cannot carry a stale list across.
  const [modelSelectionProviderId, setModelSelectionProviderId] = React.useState<string | null>(null);
  const [selectedModelIdsByProvider, setSelectedModelIdsByProvider] = React.useState<
    Record<string, string[]>
  >({});
  const [collapsed, setCollapsed] = React.useState(false);
  const [keyword, setKeyword] = React.useState('');
  const [sortMode, setSortMode] = React.useState<ProviderSortMode>('custom');
  const { viewMode, setViewMode } = useProviderListViewPrefs(`agent:${agentId}`);
  const [panels, setPanels] = React.useState<Awaited<ReturnType<typeof listPluginPanels>>>([]);
  const [installedPlugins, setInstalledPlugins] = React.useState<
    Awaited<ReturnType<typeof listInstalledPlugins>>
  >([]);
  const [batchTestingProviders, setBatchTestingProviders] = React.useState(false);
  const bridgeTheme = usePluginBridgeTheme();
  const sensors = useSensors(
    useSensor(PointerSensor, {
      activationConstraint: { distance: 8 },
    }),
    useSensor(KeyboardSensor, {
      coordinateGetter: sortableKeyboardCoordinates,
    }),
  );

  const appliedProvider = React.useMemo(
    () => providers.find((provider) => provider.isApplied) ?? null,
    [providers],
  );
  const takeoverActive = Boolean(status && status.state !== 'not_taken_over');

  /**
   * Managed official accounts live in Antigravity's own storage, so they load
   * through the native API rather than the agent's provider registry. A failure
   * stays inside the account card: it must not turn the whole page into an
   * error state, because the provider list is still usable.
   */
  const loadManagedOfficialAccounts = React.useCallback(async () => {
    setOfficialAccountsLoading(true);
    try {
      const provider = await getAntigravityOfficialProvider();
      setOfficialProvider(provider);
      setOfficialAccounts(await listAntigravityOfficialAccounts(provider.id));
      setOfficialAccountsError('');
    } catch (error) {
      setOfficialAccountsError(t('agentCli.officialLoadFailed', {
        error: error instanceof Error ? error.message : String(error),
      }));
    } finally {
      setOfficialAccountsLoading(false);
    }
  }, [t]);

  const loadAll = React.useCallback(async (silent = false) => {
    if (!agentId) {
      setLoadError(t('agentCli.notFound'));
      setLoading(false);
      return;
    }
    if (!silent) {
      setLoading(true);
    }
    try {
      const pluginList = await listPluginAgents();
      const nextAgent = pluginList.agents.find((entry) => entry.id === agentId) ?? null;
      setAgent(nextAgent);
      setLoadError(nextAgent ? '' : t('agentCli.notFoundDesc'));
      const [nextProviders, nextStatus, nextPanels, nextPlugins, nextDiagnostics, nextOfficial] =
        await Promise.all([
          listAgentProviders(agentId),
          getAgentTakeoverStatus(agentId),
          listPluginPanels().catch(() => []),
          listInstalledPlugins().catch(() => []),
          nextAgent ? diagnoseAgent(agentId).catch(() => []) : Promise.resolve([]),
          nextAgent?.capabilities?.officialAccounts?.mode === 'detect'
            ? getAgentOfficialAccountsStatus(agentId)
                .then((nextStatus) => ({ status: nextStatus, error: '' }))
                .catch((error: unknown) => ({
                  status: null,
                  error: t('agentCli.officialCheckFailed', {
                    error: error instanceof Error ? error.message : String(error),
                  }),
                }))
            : Promise.resolve({ status: null, error: '' }),
        ]);
      setProviders(nextProviders);
      setStatus(nextStatus);
      setPanels(nextPanels);
      setInstalledPlugins(nextPlugins);
      setDiagnostics(nextDiagnostics);
      setOfficialStatus(nextOfficial.status);
      setOfficialError(nextOfficial.error);
      setOfficialAccountIndex(nextAgent?.officialAccountIndex ?? 0);
      if (isManagedAntigravityAgent(nextAgent)) {
        await loadManagedOfficialAccounts();
      } else {
        // Another agent's account list must not leak into this one.
        setOfficialProvider(null);
        setOfficialAccounts([]);
        setOfficialAccountsError('');
        setOfficialAccountsLoading(false);
      }
    } catch (error) {
      setLoadError(error instanceof Error ? error.message : String(error));
    } finally {
      setLoading(false);
    }
  }, [agentId, loadManagedOfficialAccounts, t]);

  React.useEffect(() => {
    void loadAll();
  }, [loadAll]);

  const filteredProviders = React.useMemo(() => {
    const matched = filterProviderItems(providers, keyword, (provider) => [
      provider.name,
      provider.baseUrl,
      provider.defaultModel,
      provider.notes,
    ]);
    // Agent providers carry no created/last-used timestamp, so the toolbar
    // offers the basic sort set and the sorter only knows the name accessor.
    return sortProviderItems(matched, sortMode, {
      name: (provider) => provider.name,
    });
  }, [keyword, providers, sortMode]);

  const managedAntigravity = isManagedAntigravityAgent(agent);
  // The account card cannot answer a provider query, and leaving it in would
  // make "no matches" look like a list that still has a member.
  const showManagedOfficialCard = managedAntigravity && keyword.trim() === '';

  /**
   * The one ordering that mixes provider cards with the official-account card.
   *
   * `officialAccountIndex` counts providers, so it must be clamped before use:
   * deleting providers can leave it pointing past the end.
   */
  const sortableItemIds = React.useMemo(() => {
    const ids = providers.map((provider) => provider.id);
    if (showManagedOfficialCard) {
      ids.splice(Math.min(officialAccountIndex, ids.length), 0, OFFICIAL_ACCOUNT_CARD_ID);
    }
    return ids;
  }, [providers, officialAccountIndex, showManagedOfficialCard]);

  // An applied provider owns the current takeover; deleting it in a batch
  // would silently drop the agent back to direct mode.
  const batchSelectableIds = React.useMemo(
    () => filteredProviders.filter((provider) => !provider.isApplied).map((provider) => provider.id),
    [filteredProviders],
  );
  const batch = useProviderBatchSelection({
    allIds: batchSelectableIds,
    onBatchDelete: async (ids) => {
      try {
        for (const id of ids) {
          await deleteAgentProvider(agentId, id);
        }
        await loadAll(true);
        return true;
      } catch (error) {
        message.error(error instanceof Error ? error.message : String(error));
        return false;
      }
    },
  });

  const previewConfigEnabled = agent?.capabilities?.previewConfig === true;
  // `full` moves model editing out of the provider dialog and onto the model
  // card section; the default `provider` keeps the historical layout.
  const modelManagement = agent?.capabilities?.models?.management === 'full';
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
  const officialAccountsMode = agent?.capabilities?.officialAccounts?.mode ?? 'none';
  const commonConfigEnabled = agent?.capabilities?.commonConfig === true;
  const providerListCapabilities = agent?.capabilities?.providerList;
  const batchTestEnabled = providerListCapabilities?.batchTest === true;
  const dragSortEnabled = providerListCapabilities?.dragSort === true;
  // Search and non-custom sort modes bypass sort_index, so dragging would
  // persist a stale custom order; dnd is only enabled in custom mode with no
  // active search.
  const canDragProviders = dragSortEnabled
    && sortMode === 'custom'
    && keyword.trim() === ''
    && !batch.selectionMode;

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

  /**
   * Save an applied provider through the same unapply → write → re-engage
   * sequence the native CLI pages use (`saveProviderWithGatewayReengage`):
   * the agent config must leave the gateway before the row is written, and a
   * failed write must not silently leave the agent unapplied.
   *
   * `providerWasApplied` must be captured before the unapply clears the DB
   * `is_applied` flag. The helper never rolls the DB back: when the write
   * fails, the row keeps the previous value, the takeover is re-engaged, and
   * the caller surfaces the error.
   */
  const saveProviderWithTakeoverReengage = React.useCallback(async (
    providerWasApplied: boolean,
    fallbackProviderId: string,
    write: () => Promise<AgentProvider>,
  ): Promise<{ saved: AgentProvider; reengaged: boolean }> => {
    if (!providerWasApplied || !takeoverActive) {
      return { saved: await write(), reengaged: false };
    }

    setStatus(await restoreAgentDirect(agentId));

    let saved: AgentProvider | null = null;
    let writeError: unknown = null;
    try {
      saved = await write();
    } catch (error) {
      writeError = error;
    }

    let reengageError: unknown = null;
    try {
      setStatus(await applyAgentProvider(agentId, saved?.id ?? fallbackProviderId));
    } catch (error) {
      reengageError = error;
    }

    // Mirror the shared helper: always finish, so a failed save cannot drop
    // the takeover. Both failures keep their own message.
    if (writeError && reengageError) {
      throw new Error(
        `Provider save failed: ${String(writeError)}; re-engaging the gateway also failed: ${String(reengageError)}`,
      );
    }
    if (writeError) {
      throw writeError;
    }
    if (reengageError) {
      throw reengageError;
    }
    return { saved: saved as AgentProvider, reengaged: true };
  }, [agentId, takeoverActive]);

  const handleSubmitProvider = async (values: AgentProviderFormValues) => {
    if (!providerModal) {
      return;
    }
    const source = providerModal.provider;
    // A copy is a create: it must not update the row it was cloned from (whose
    // id was only borrowed to key the form).
    const existing = providerModal.isCopy ? undefined : source;
    // With `models.management = "full"` the dialog does not own the model list:
    // preserve what the card section stored instead of sending a stale copy.
    const ids = modelManagement ? [] : parseModelIds(values.modelIds);
    const input: AgentProviderInput = {
      name: values.name.trim(),
      baseUrl: values.baseUrl.trim(),
      apiKey: values.apiKey.trim(),
      apiFormat: values.apiFormat,
      defaultModel: modelManagement
        ? existing?.defaultModel ?? source?.defaultModel ?? ''
        : values.defaultModel ?? ids[0] ?? '',
      models: modelManagement
        ? existing?.models ?? source?.models ?? []
        : ids.map<AgentModel>((id) => {
          // Reuse the stored metadata of an id the provider already had; a
          // newly typed id gets the same defaults the backend would apply.
          const known = source?.models.find((model) => model.id === id);
          return known ?? {
            id,
            name: id,
            maxContextTokens: null,
            maxOutputTokens: null,
            supportsImages: false,
            supportsThinking: false,
          };
        }),
      notes: values.notes ?? '',
    };
    try {
      const providerWasApplied = existing?.isApplied === true;
      const { reengaged } = await saveProviderWithTakeoverReengage(
        providerWasApplied,
        existing?.id ?? '',
        () => (existing
          ? updateAgentProvider(agentId, existing.id, input)
          : createAgentProvider(agentId, input)),
      );
      message.success(
        reengaged
          ? t('agentCli.reappliedNotice', { tool: localizedName })
          : t('agentCli.saved'),
      );
      setProviderModal(null);
      await loadAll(true);
    } catch (error) {
      // The dialog stays open (the page keeps `providerModal`); the user can
      // fix the input and retry. The row keeps whatever the write stored and
      // the takeover was re-engaged, so the list must be refreshed.
      message.error(error instanceof Error ? error.message : String(error));
      await loadAll(true);
    }
  };

  /**
   * Persist a model-list change through the same re-engage wrapper as the
   * provider dialog, so an applied provider's edit always unapplies the agent
   * before the write and re-applies afterwards.
   *
   * `notes` is deliberately absent: the backend treats a missing `notes` as
   * "keep the stored note", so model saves, model fetches and plugin syncs
   * cannot wipe a note the user wrote in the provider dialog.
   */
  const updateProviderModels = async (
    provider: AgentProvider,
    models: AgentModel[],
    defaultModel?: string,
  ) => {
    try {
      const { saved } = await saveProviderWithTakeoverReengage(
        provider.isApplied,
        provider.id,
        () => updateAgentProvider(agentId, provider.id, {
          name: provider.name,
          baseUrl: provider.baseUrl,
          apiKey: provider.apiKey,
          apiFormat: provider.apiFormat,
          defaultModel: defaultModel ?? provider.defaultModel,
          models,
        }),
      );
      return saved;
    } finally {
      await loadAll(true);
    }
  };

  // ---- Full model management (`capabilities.models.management = "full"`) ----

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

  const handleReorderAgentModels = async (provider: AgentProvider, orderedModelIds: string[]) => {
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

  const handleApply = async (provider: AgentProvider) => {
    setBusyProviderId(provider.id);
    try {
      const next = await applyAgentProvider(agentId, provider.id);
      setStatus(next);
      message.success(t('agentCli.appliedNotice', { tool: localizedName }));
      await loadAll(true);
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyProviderId(null);
    }
  };

  const handleUnapply = async () => {
    setUnapplyBusy(true);
    try {
      const next = await restoreAgentDirect(agentId);
      setStatus(next);
      message.success(t('agentCli.unappliedNotice', { tool: localizedName }));
      await loadAll(true);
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

  /** "获取模型" opens the shared selection dialog instead of replacing the list. */
  const handleOpenFetchModels = (provider: AgentProvider) => {
    setFetchModelsProviderId(provider.id);
  };

  /**
   * Apply the shared `FetchModelsModal` result.
   *
   * The dialog owns discovery and selection; this page only merges the chosen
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
  const handleOpenModelTest = (provider: AgentProvider) => {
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

  /** Direct single-model probe used by the provider batch test. */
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

  // ---- Managed official-account actions (native Antigravity storage) ----

  const handleOfficialLogin = async () => {
    if (!officialProvider) {
      return;
    }
    setOfficialOauthPending(true);
    message.loading({
      content: t('agentCli.officialLoginPending'),
      key: 'agent-official-oauth',
      duration: 0,
    });
    try {
      await startAntigravityOfficialAccountOauth(officialProvider.id);
      await loadManagedOfficialAccounts();
      message.success({
        content: t('agentCli.officialLoginSuccess'),
        key: 'agent-official-oauth',
      });
    } catch (error) {
      message.error({
        content: (error instanceof Error ? error.message : String(error)) || t('common.error'),
        key: 'agent-official-oauth',
      });
    } finally {
      setOfficialOauthPending(false);
    }
  };

  const handleOfficialSaveCurrent = async () => {
    if (!officialProvider) {
      return;
    }
    const virtualAccount = officialAccounts.find((account) => account.isVirtual);
    if (!virtualAccount) {
      return;
    }
    setOfficialPending({ accountId: virtualAccount.id, action: 'save' });
    try {
      await saveAntigravityOfficialLocalAccount(officialProvider.id);
      message.success(t('antigravity.officialAccounts.saveLocalSuccess'));
      await loadManagedOfficialAccounts();
    } catch (error) {
      message.error((error instanceof Error ? error.message : String(error)) || t('common.error'));
    } finally {
      setOfficialPending(null);
    }
  };

  const handleOfficialApply = async (account: AntigravityOfficialAccount) => {
    if (!officialProvider) {
      return;
    }
    setOfficialPending({ accountId: account.id, action: 'apply' });
    try {
      await applyAntigravityOfficialAccount(officialProvider.id, account.id);
      message.success(t('common.success'));
      await loadManagedOfficialAccounts();
    } catch (error) {
      message.error((error instanceof Error ? error.message : String(error)) || t('common.error'));
    } finally {
      setOfficialPending(null);
    }
  };

  const handleOfficialDelete = (account: AntigravityOfficialAccount) => {
    if (!officialProvider) {
      return;
    }
    // The applied account is the live login; deleting it would leave the
    // client signed out with no way back through this list.
    if (account.isApplied) {
      message.warning(t('antigravity.provider.appliedCannotDelete'));
      return;
    }
    modal.confirm({
      title: t('antigravity.provider.officialAccountDeleteConfirm', {
        name: account.email || account.projectId || account.name,
      }),
      okText: t('common.delete'),
      cancelText: t('common.cancel'),
      okButtonProps: { danger: true },
      onOk: async () => {
        setOfficialPending({ accountId: account.id, action: 'delete' });
        try {
          await deleteAntigravityOfficialAccount(officialProvider.id, account.id);
          message.success(t('common.success'));
          await loadManagedOfficialAccounts();
        } catch (error) {
          message.error(
            (error instanceof Error ? error.message : String(error)) || t('common.error'),
          );
        } finally {
          setOfficialPending(null);
        }
      },
    });
  };

  const handleOfficialRefresh = async (account: AntigravityOfficialAccount) => {
    if (!officialProvider) {
      return;
    }
    setOfficialPending({ accountId: account.id, action: 'refresh' });
    try {
      const refreshed = await refreshAntigravityOfficialAccountLimits(
        officialProvider.id,
        account.id,
      );
      if (account.isVirtual) {
        // The virtual row is not stored, so a reload would not be able to
        // return it; replace it in place instead.
        setOfficialAccounts((previous) => previous.map((item) => (
          item.id === account.id ? refreshed : item
        )));
      } else {
        await loadManagedOfficialAccounts();
      }
      message.success(t('antigravity.officialAccounts.refreshSuccess'));
    } catch (error) {
      message.error((error instanceof Error ? error.message : String(error)) || t('common.error'));
    } finally {
      setOfficialPending(null);
    }
  };

  const handleOfficialViewDetails = (account: AntigravityOfficialAccount) => {
    setOfficialDetails(account);
  };

  const handleOfficialCopyToken = async (
    account: AntigravityOfficialAccount,
    tokenKind: 'access' | 'refresh',
  ) => {
    if (!officialProvider) {
      return;
    }
    try {
      // The backend copies straight into the clipboard; the token value never
      // enters this page's state, logs, or error text.
      await copyAntigravityOfficialAccountToken(officialProvider.id, account.id, tokenKind);
      message.success(t('common.copied'));
    } catch (error) {
      message.error((error instanceof Error ? error.message : String(error)) || t('common.error'));
    }
  };

  const handleProviderDragEnd = async (event: DragEndEvent) => {
    const { active, over } = event;
    if (!over || active.id === over.id) {
      return;
    }
    // Indices come from the merged ordering, not from `providers`: the
    // official-account card is one of the items and shifts every index below it.
    const oldIndex = sortableItemIds.indexOf(String(active.id));
    const newIndex = sortableItemIds.indexOf(String(over.id));
    if (oldIndex < 0 || newIndex < 0) {
      return;
    }

    const nextIds = arrayMove(sortableItemIds, oldIndex, newIndex);
    const nextProviderIds = nextIds.filter((id) => id !== OFFICIAL_ACCOUNT_CARD_ID);
    const nextCardIndex = nextIds.indexOf(OFFICIAL_ACCOUNT_CARD_ID);
    const providerOrderChanged = nextProviderIds.some(
      (id, index) => id !== providers[index]?.id,
    );
    const cardSlotChanged = showManagedOfficialCard
      && nextCardIndex !== officialAccountIndex;

    // Optimistic: the list resequences immediately and reloads from the backend
    // afterwards; a failure restores both orders.
    const previousProviders = providers;
    const previousCardIndex = officialAccountIndex;
    const providerById = new Map(providers.map((provider) => [provider.id, provider]));
    setProviders(
      nextProviderIds
        .map((id) => providerById.get(id))
        .filter((provider): provider is AgentProvider => Boolean(provider)),
    );
    if (showManagedOfficialCard) {
      setOfficialAccountIndex(Math.max(nextCardIndex, 0));
    }

    try {
      if (providerOrderChanged) {
        await reorderAgentProviders(agentId, nextProviderIds);
      }
      if (cardSlotChanged) {
        await setPluginAgentOfficialAccountIndex(agentId, nextCardIndex);
      }
      await loadAll(true);
    } catch (error) {
      setProviders(previousProviders);
      setOfficialAccountIndex(previousCardIndex);
      message.error(error instanceof Error ? error.message : String(error));
    }
  };

  const handleOpenPreview = async () => {
    setPreviewFiles([]);
    setPreviewOpen(true);
    setPreviewBusy(true);
    try {
      setPreviewFiles(await previewAgentConfig(agentId));
    } catch (error) {
      setPreviewOpen(false);
      message.error(t('agentCli.previewLoadFailed', {
        error: error instanceof Error ? error.message : String(error),
      }));
    } finally {
      setPreviewBusy(false);
    }
  };

  const handleRefreshOfficialAccounts = async () => {
    setOfficialBusy(true);
    try {
      setOfficialStatus(await getAgentOfficialAccountsStatus(agentId));
      setOfficialError('');
    } catch (error) {
      message.error(t('agentCli.officialCheckFailed', {
        error: error instanceof Error ? error.message : String(error),
      }));
    } finally {
      setOfficialBusy(false);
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

  const buildCardModel = (provider: AgentProvider): ProviderCardModel => ({
    id: provider.id,
    name: provider.name,
    baseUrl: provider.baseUrl,
  });

  /**
   * The second line of the list card.
   *
   * `ProviderCardModel.meta` is not the line's source — the three styles read
   * `metaEntries`, which is why the row stayed empty when the facts lived in
   * `meta`. The order reads endpoint → protocol → default model → note.
   */
  const buildMetaEntries = (provider: AgentProvider): ProviderCardMetaEntry[] => {
    const entries: ProviderCardMetaEntry[] = [
      { kind: 'code', value: provider.baseUrl },
      { kind: 'tag', value: t(`agentCli.apiFormatOptions.${provider.apiFormat}`), color: 'blue' },
      {
        kind: 'code',
        label: t('agentCli.defaultModel'),
        value: provider.defaultModel || t('common.notSet'),
      },
    ];
    if (provider.notes) {
      entries.push({ kind: 'text', value: provider.notes });
    }
    return entries;
  };

  const buildCardState = (provider: AgentProvider): ProviderCardState => ({
    isDisabled: provider.isDisabled,
    onToggleDisabled: (enabled) => void handleToggleDisabled(provider, enabled),
    pluginBadge: provider.pluginProviderId
      ? { label: t('plugins.kind.provider'), providerId: provider.pluginProviderId }
      : undefined,
    dimmed: provider.isDisabled,
    accent: provider.isApplied ? 'applied' : undefined,
    draggable: canDragProviders,
    sortableId: provider.id,
    selectable: batch.selectionMode && batch.isSelectable(provider.id),
    selected: batch.selectedIds.has(provider.id),
    onSelectChange: (checked) => batch.toggleSelect(provider.id, checked),
    selectDisabledReason:
      batch.selectionMode && provider.isApplied
        ? t('agentCli.appliedCannotBatchDelete')
        : undefined,
  });

  const buildCardActions = (provider: AgentProvider): ProviderCardActions => {
    const showsUnapply = takeoverActive && provider.isApplied;
    // A plugin agent never talks to the upstream provider directly: applying
    // writes the gateway URL into the agent's own config, and unapplying
    // restores the agent's official configuration (Antigravity goes back to
    // Google login). This is NOT the native CLIs' "restore direct" (which
    // writes the provider's endpoint into the CLI), so protocol comparison
    // must not gate it; only a missing backup makes the unapply impossible.
    const unapplyUnavailable = provider.isApplied && takeoverActive
      && status !== null && !status.canRestoreDirect;
    const primaryBlockedReason = provider.isDisabled
      ? t('agentCli.disabled')
      : showsUnapply && unapplyUnavailable
        ? t('agentCli.state.restoreUnavailable')
        : undefined;
    const primaryBlocked = provider.isDisabled
      || (showsUnapply && unapplyUnavailable);
    return {
      onEdit: () => openEditModal(provider),
      onCopy: () => handleCopyProvider(provider),
      onDelete: () => handleDelete(provider),
      deleteDisabledReason: provider.isApplied ? t('agentCli.deleteApplied') : undefined,
      onSyncPluginModels: provider.pluginProviderId
        ? () => void handleSyncPluginModels(provider)
        : undefined,
      onFetchModels: agent?.ui.supportsModelFetch
        ? () => handleOpenFetchModels(provider)
        : undefined,
      // The grid has no model section; without this the full-management model
      // list would become unreachable after switching to the compact layout.
      onAddModel: modelManagement ? () => openAddModelModal(provider) : undefined,
      onTestConnectivity: () => handleOpenModelTest(provider),
      primaryAction: {
        label: showsUnapply ? t('agentCli.unapply') : t('agentCli.apply'),
        onClick: () => (showsUnapply ? void handleUnapply() : void handleApply(provider)),
        loading: busyProviderId === provider.id || unapplyBusy,
        disabled: primaryBlocked,
        disabledReason: primaryBlockedReason,
        // `locked` keeps the greyed action visible with its reason; the shared
        // renderer reads `tooltip` on that branch.
        locked: primaryBlocked,
        tooltip: primaryBlocked ? primaryBlockedReason : undefined,
      },
    };
  };

  const buildModelSection = (provider: AgentProvider): ProviderCardModels => {
    const shared: ProviderCardModels = {
      models: provider.models.map((model) => ({
        id: model.id,
        name: model.name,
        contextLimit: model.maxContextTokens ?? undefined,
        outputLimit: model.maxOutputTokens ?? undefined,
        isPrimary: model.id === provider.defaultModel,
      })),
      onSetPrimaryModel: (modelId) => {
        void updateProviderModels(provider, provider.models, modelId).catch((error: unknown) => {
          message.error(error instanceof Error ? error.message : String(error));
        });
      },
      onFetchModels: agent?.ui.supportsModelFetch
        ? () => handleOpenFetchModels(provider)
        : undefined,
      fetchDisabled: provider.isDisabled,
      fetchDisabledTooltip: provider.isDisabled ? t('agentCli.disabled') : undefined,
      // The SOP's probe entry is the model toolbar, and it opens the shared
      // per-model connectivity dialog (`ProviderConnectivityTestModal`).
      onTestModels: () => handleOpenModelTest(provider),
      testModelsDisabled: provider.isDisabled || provider.models.length === 0,
      testModelsDisabledTooltip: provider.isDisabled
        ? t('agentCli.disabled')
        : provider.models.length === 0
          ? t('common.modelMissing')
          : undefined,
    };

    if (!modelManagement) {
      // Legacy `provider` tier: the provider dialog owns the model list, so
      // these row actions only open that dialog (or rewrite the same list).
      return {
        ...shared,
        onAddModel: () => openEditModal(provider),
        onEditModel: () => openEditModal(provider),
        onDeleteModel: (modelId) => {
          const models = provider.models.filter((model) => model.id !== modelId);
          void updateProviderModels(
            provider,
            models,
            provider.defaultModel === modelId ? models[0]?.id ?? '' : provider.defaultModel,
          ).catch((error: unknown) => {
            message.error(error instanceof Error ? error.message : String(error));
          });
        },
      };
    }

    return {
      ...shared,
      onAddModel: () => openAddModelModal(provider),
      onEditModel: (modelId) => openEditModelModal(provider, modelId),
      onCopyModel: (modelId) => openCopyModelModal(provider, modelId),
      onDeleteModel: (modelId) => void handleDeleteAgentModel(provider, modelId),
      onReorderModels: (orderedModelIds) => void handleReorderAgentModels(provider, orderedModelIds),
      modelsDraggable: true,
      modelSelectionMode: modelSelectionProviderId === provider.id,
      selectedModelIds: selectedModelIdsByProvider[provider.id] ?? [],
      onToggleModelSelection: (modelId, selected) =>
        handleToggleModelSelection(provider.id, modelId, selected),
      onToggleBatchDeleteMode: () => toggleModelBatchDeleteMode(provider.id),
      onBatchDeleteModels: () => handleBatchDeleteAgentModels(provider),
    };
  };

  /** The state tags of a provider, shared by both layouts. */
  const renderProviderStatusTags = (provider: AgentProvider) => (
    <>
      {provider.isApplied ? <Tag color="blue">{t('agentCli.applied')}</Tag> : null}
      {provider.isDisabled ? <Tag>{t('agentCli.disabled')}</Tag> : null}
    </>
  );

  /**
   * The detail sidebar's content, in the order a reader asks about a provider:
   * where it points, what it can serve (the catalog), and the note the user
   * left. The card view states one model and the primary action; everything
   * else about the provider lives here.
   */
  const buildDetailSections = (
    provider: AgentProvider,
    modelSection: ProviderCardModels,
  ): ProviderDetailSection[] => {
    const sections: ProviderDetailSection[] = [{
      key: 'connection',
      title: t('common.provider.connectionTitle'),
      fields: [
        {
          key: 'baseUrl',
          label: t('agentCli.baseUrl'),
          value: provider.baseUrl,
          emptyText: t('common.provider.notConfigured'),
          copyable: true,
        },
        {
          key: 'apiFormat',
          label: t('agentCli.apiFormat'),
          value: t(`agentCli.apiFormatOptions.${provider.apiFormat}`),
        },
        {
          key: 'apiKey',
          label: t('agentCli.apiKey'),
          value: provider.apiKey,
          emptyText: t('common.provider.notConfigured'),
          copyable: true,
          elideMiddle: true,
        },
        {
          key: 'defaultModel',
          label: t('agentCli.defaultModel'),
          value: provider.defaultModel,
          emptyText: t('common.provider.notConfigured'),
        },
      ],
    }, {
      key: 'catalog',
      // The section brings its own header and toolbar, so it carries no title
      // of its own — same as the Codex detail sidebar.
      content: (
        <ProviderModelSection
          providerId={provider.id}
          modelSection={modelSection}
          appearance="detail"
        />
      ),
    }];
    if (provider.notes) {
      sections.push({
        key: 'notes',
        title: t('common.provider.notes'),
        content: <Text type="secondary" style={{ fontSize: 12 }}>{provider.notes}</Text>,
      });
    }
    return sections;
  };

  const renderListCard = (provider: AgentProvider) => {
    const sharedProps = {
      provider: buildCardModel(provider),
      providerState: buildCardState(provider),
      actions: buildCardActions(provider),
      modelSection: buildModelSection(provider),
      nameTags: renderProviderStatusTags(provider),
      metaEntries: buildMetaEntries(provider),
    };
    if (agent?.ui.cardStyle === 'claude') {
      return <ClaudeStyleCard {...sharedProps} />;
    }
    if (agent?.ui.cardStyle === 'opencode') {
      return <OpenCodeStyleCard {...sharedProps} />;
    }
    return <CodexStyleCard {...sharedProps} />;
  };

  const renderCompactCard = (provider: AgentProvider) => {
    // One actions object for the cell and its sidebar, so the two layouts
    // cannot disagree about what the provider offers.
    const actions = buildCardActions(provider);
    const modelSection = buildModelSection(provider);
    return (
      <ProviderCompactCard
        provider={buildCardModel(provider)}
        providerState={buildCardState(provider)}
        actions={actions}
        nameTags={renderProviderStatusTags(provider)}
        subtitle={[{ label: t('agentCli.defaultModel'), value: provider.defaultModel || '—' }]}
        extraMenuItems={[
          ...(modelManagement
            ? [{
                key: 'addModel',
                label: t('common.model.addModel'),
                icon: <PlusOutlined />,
                disabled: provider.isDisabled,
              }]
            : []),
          ...(agent?.ui.supportsModelFetch
            ? [{
                key: 'fetchModels',
                label: t('agentCli.fetchModels'),
                icon: <SyncOutlined />,
                disabled: provider.isDisabled,
              }]
            : []),
          {
            key: 'testConnectivity',
            label: t('agentCli.testConnectivity'),
            icon: <ThunderboltOutlined />,
            disabled: provider.isDisabled,
          },
        ]}
        // Passing `detail` is what makes the cell clickable; without it the
        // body has nowhere to open and the whole card is a dead surface.
        detail={{
          title: <ProviderNameLink name={provider.name} baseUrl={provider.baseUrl} />,
          statusTags: renderProviderStatusTags(provider),
          sections: buildDetailSections(provider, modelSection),
          primaryActions: renderProviderPrimaryAction(actions.primaryAction),
          secondaryActions: (
            <Space size={4} wrap>
              <Button
                size="small"
                type="text"
                icon={<ApiOutlined />}
                onClick={() => void handleTestConnectivity(provider)}
                disabled={provider.isDisabled || busyProviderId === provider.id}
                title={provider.isDisabled ? t('agentCli.disabled') : undefined}
              >
                {t('agentCli.testConnectivity')}
              </Button>
              <Button
                size="small"
                type="text"
                icon={<EditOutlined />}
                onClick={() => openEditModal(provider)}
              >
                {t('common.edit')}
              </Button>
              <Button
                size="small"
                type="text"
                icon={<CopyOutlined />}
                onClick={() => handleCopyProvider(provider)}
              >
                {t('common.copy')}
              </Button>
              <Button
                size="small"
                type="text"
                danger
                icon={<DeleteOutlined />}
                onClick={() => handleDelete(provider)}
                disabled={provider.isApplied}
                title={provider.isApplied ? t('agentCli.deleteApplied') : undefined}
              >
                {t('common.delete')}
              </Button>
            </Space>
          ),
        }}
      />
    );
  };

  if (loading) {
    return (
      <div style={{ padding: 24, textAlign: 'center' }}>
        <Spin />
      </div>
    );
  }

  if (!agent || loadError) {
    return (
      <div style={{ padding: 24 }}>
        <Alert type="error" showIcon message={t('agentCli.notFound')} description={loadError} />
      </div>
    );
  }

  const primaryFile = agent.files.find((file) => file.primary) ?? agent.files[0];
  const openPrimaryFileFolder = () => {
    if (!primaryFile) {
      return;
    }
    const target = primaryFile.exists
      ? primaryFile.resolvedPath
      // A missing config has no entry to reveal; open the directory that would
      // hold it so the user can see whether the app ever created one.
      : primaryFile.resolvedPath.replace(/[\\/][^\\/]+$/, '');
    void revealItemInDir(target).catch((error: unknown) => {
      message.error(error instanceof Error ? error.message : String(error));
    });
  };

  const localizedDescription =
    localizedNoticeText(agent.descriptionI18n, i18n.language) || agent.description;
  const promptInstructions = agent.library?.instructions?.trim() ?? '';
  // The manifest must opt in twice: the capability gates the section and
  // `library.instructions` names the one file the backend may write.
  const promptEnabled = agent.capabilities?.prompt === true && promptInstructions !== '';
  // `sessionTool` names a provider the shared session-manager backend knows
  // (`antigravity`), so a manifest typo hides the section instead of mounting a
  // panel that would fail every list call.
  const sessionTool = agent.capabilities?.sessionTool;
  const sessionManagerEnabled = isSessionTool(sessionTool);
  // Warnings are one-line facts, not banners: they sit directly under the
  // manifest description so they stay visible without a full-width Alert
  // pushing the provider list down the page. Errors keep the alert treatment.
  const warningDiagnostics = diagnostics.filter(
    (notice) =>
      notice.level === 'warning'
      // In detect mode the official-account card inside the provider list owns
      // this sentence. A page-level line on top of it repeats the same fact,
      // so only the card explains the conflict.
      && !(notice.code === 'google_login_conflict' && officialAccountsMode === 'detect'),
  );
  const alertDiagnostics = diagnostics.filter((notice) => notice.level === 'error');
  // `takeover_applied` is the normal state: the applied card's tag owns that
  // fact, so no persistent banner. Only abnormal takeover states need a line
  // under the description (stopped gateway, drifted files, missing backups…).
  const takeoverWarning = status
    && status.state !== 'not_taken_over'
    && status.state !== 'takeover_applied'
    ? status
    : null;
  const hintLines: string[] = [];
  const seenHints = new Set<string>();
  const addHintLine = (text: string) => {
    const line = text.trim();
    if (!line || seenHints.has(line)) {
      return;
    }
    seenHints.add(line);
    hintLines.push(line);
  };
  addHintLine(agent.notice);
  addHintLine(t('agentCli.providerHint'));
  // The conflict warning stays inside the official-account card, but the
  // restart requirement applies to every gateway apply and has no other home.
  addHintLine(t('agentCli.restartHint', { tool: localizedName }));
  addHintLine(
    [
      `${t('agentCli.gatewayProtocol')}: ${agent.gateway.protocol}`,
      agent.gateway.usageGroup
        ? `${t('agentCli.usageGroup')}: ${agent.gateway.usageGroup}`
        : '',
    ].filter(Boolean).join(' · '),
  );

  // The official-account block is a peer of the provider cards, so it lives
  // inside the provider collection rather than in a card of its own below the
  // list. A search hides it: it cannot answer a provider query, and leaving it
  // in would make "no matches" look like a list that still has a member.
  const showDetectOfficialCard = officialAccountsMode === 'detect' && keyword.trim() === '';
  // `detect` is existence-only, so the page knows that a login exists but not
  // which account it is. Show one aggregate row instead of exposing the raw
  // credential file paths; the agy page's account rows need identity data the
  // plugin runtime deliberately never reads.
  const officialAccountRows: OfficialAccountRowView[] = officialStatus?.signedIn
    ? [
        {
          id: 'current',
          label: t('agentCli.officialAccountCurrent'),
          kindTag: t('agentCli.officialSignedIn'),
          metaLines: [t('agentCli.officialAccountManagedByClient')],
          isApplied: true,
          isVirtual: false,
        },
      ]
    : [];
  const detectOfficialAccountsCard = (
    <Card size="small" style={{ height: '100%' }}>
      {officialError ? (
        <Alert
          type="warning"
          showIcon
          message={officialError}
          action={(
            <Button
              size="small"
              icon={<SyncOutlined />}
              loading={officialBusy}
              onClick={() => void handleRefreshOfficialAccounts()}
            >
              {t('common.refresh')}
            </Button>
          )}
        />
      ) : !officialStatus ? (
        <div style={{ padding: 24, textAlign: 'center' }}>
          <Spin />
        </div>
      ) : (
        <OfficialAccountsSection
          variant="standalone"
          headingTitle={t('agentCli.officialAccountsTitle')}
          listTitle={t('common.officialAccount.listTitle')}
          hint={
            officialStatus.conflictWithGateway
              ? t('agentCli.officialConflictHint')
              : t('agentCli.officialGenericHint')
          }
          emptyText={t('agentCli.officialSignedOut')}
          accounts={officialAccountRows}
          collapsed={officialCollapsed}
          onToggleCollapsed={() => setOfficialCollapsed((current) => !current)}
          loginAction={(
            <Button
              type="text"
              size="small"
              icon={<SyncOutlined />}
              style={{ fontSize: 12 }}
              loading={officialBusy}
              onClick={() => void handleRefreshOfficialAccounts()}
            >
              {t('common.refresh')}
            </Button>
          )}
        />
      )}
    </Card>
  );

  /**
   * The managed account card is a sortable member of the collection, so it is
   * rendered through the same list assembly as the provider cards. `viewMode`
   * decides which of its two shapes it wears.
   */
  const managedOfficialAccountsCard = showManagedOfficialCard ? (
    <AgentOfficialAccountCard
      accounts={officialAccounts}
      loading={officialAccountsLoading}
      error={officialAccountsError}
      takeoverActive={takeoverActive}
      oauthPending={officialOauthPending}
      pending={officialPending}
      sortableId={OFFICIAL_ACCOUNT_CARD_ID}
      dragDisabled={!canDragProviders}
      viewMode={viewMode}
      onLogin={() => void handleOfficialLogin()}
      onSaveCurrent={() => void handleOfficialSaveCurrent()}
      onApply={(account) => void handleOfficialApply(account)}
      onDelete={(account) => handleOfficialDelete(account)}
      onRefresh={(account) => void handleOfficialRefresh(account)}
      onViewDetails={(account) => handleOfficialViewDetails(account)}
      onRetry={() => void loadManagedOfficialAccounts()}
    />
  ) : null;

  /**
   * Where the card lands among the *visible* provider cards.
   *
   * A search filter hides providers the index still counts (and the card itself
   * is hidden then), so the slot is the number of providers above the card that
   * survived the filter.
   */
  const officialAccountSlot = (() => {
    const visibleIds = new Set(filteredProviders.map((provider) => provider.id));
    const above = providers
      .slice(0, Math.min(officialAccountIndex, providers.length))
      .filter((provider) => visibleIds.has(provider.id));
    return Math.min(above.length, filteredProviders.length);
  })();

  const listItems: AgentProviderListItem[] = filteredProviders.map((provider) => ({
    kind: 'provider' as const,
    provider,
  }));
  if (showDetectOfficialCard) {
    listItems.unshift({ kind: 'detect-official' });
  }
  if (showManagedOfficialCard) {
    listItems.splice(Math.min(officialAccountSlot, listItems.length), 0, { kind: 'official' });
  }

  const officialMemberCount =
    (showDetectOfficialCard ? 1 : 0) + (showManagedOfficialCard ? 1 : 0);
  const providerListCount = providers.length + officialMemberCount;
  const visibleProviderCount = filteredProviders.length + officialMemberCount;

  const renderProviderListItem = (item: AgentProviderListItem) => {
    if (item.kind === 'official') {
      return managedOfficialAccountsCard;
    }
    if (item.kind === 'detect-official') {
      return detectOfficialAccountsCard;
    }
    return viewMode === 'card' ? renderCompactCard(item.provider) : renderListCard(item.provider);
  };

  const providerCollection = viewMode === 'card' ? (
    <ProviderCardGrid
      items={listItems}
      getKey={(item) => (item.kind === 'provider' ? item.provider.id : item.kind)}
      renderItem={renderProviderListItem}
    />
  ) : (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
      {listItems.map((item) => (
        <React.Fragment key={item.kind === 'provider' ? item.provider.id : item.kind}>
          {renderProviderListItem(item)}
        </React.Fragment>
      ))}
    </div>
  );

  return (
    <SectionSidebarLayout
      sidebarTitle={localizedName}
      sidebarHidden={sidebarHidden}
      getIcon={(id) => {
        if (id.endsWith('-providers')) {
          return <DatabaseOutlined />;
        }
        if (id.endsWith('-prompt')) {
          return <FileTextOutlined />;
        }
        if (id.endsWith('-sessions')) {
          return <MessageOutlined />;
        }
        return null;
      }}
    >
      <CodingPageHeader
        title={localizedName}
        docsUrl={agent.capabilities?.docsUrl ?? undefined}
        configPath={primaryFile?.path ?? '—'}
        configPathKind="file"
        onPreviewConfig={previewConfigEnabled ? () => void handleOpenPreview() : undefined}
        onOpenFolder={primaryFile ? openPrimaryFileFolder : undefined}
        onRefresh={() => void loadAll()}
        onMoreOptions={() => setSettingsModalOpen(true)}
        extraActions={
          <Text type="secondary" style={{ fontSize: 12 }}>
            v{agent.version} · {agent.source === 'builtin' ? t('agentCli.sourceBuiltin') : t('agentCli.sourcePlugin')}
          </Text>
        }
      />

      {localizedDescription ? (
        <Text
          type="secondary"
          style={{
            display: 'block',
            fontSize: 12,
            marginBottom: takeoverWarning || warningDiagnostics.length > 0 ? 4 : 16,
          }}
        >
          {localizedDescription}
        </Text>
      ) : null}

      {takeoverWarning ? (
        <Text type="warning" style={{ display: 'block', fontSize: 12, marginBottom: 12 }}>
          <WarningOutlined style={{ marginRight: 6 }} />
          {[
            stateLabel(takeoverWarning.state, t),
            takeoverWarning.baseOrigin
              ? `${t('agentCli.gatewayOrigin')}: ${takeoverWarning.baseOrigin}`
              : '',
            takeoverWarning.model
              ? `${t('agentCli.defaultModel')}: ${takeoverWarning.model}`
              : '',
            takeoverWarning.message ?? '',
          ].filter(Boolean).join(' · ')}
        </Text>
      ) : null}

      {warningDiagnostics.map((notice, index) => {
        const message = localizedNoticeText(notice.message, i18n.language);
        if (!message) {
          return null;
        }
        return (
          <Text
            key={`${notice.code}:${index}`}
            type="warning"
            style={{ display: 'block', fontSize: 12, marginBottom: 12 }}
          >
            <WarningOutlined style={{ marginRight: 6 }} />
            {message}
          </Text>
        );
      })}

      {!agent.enabled ? (
        <Alert type="warning" showIcon style={{ marginBottom: 16 }} message={t('agentCli.disabled')} />
      ) : null}

      {alertDiagnostics.map((notice, index) => {
        const title = localizedNoticeText(notice.title, i18n.language);
        const description = localizedNoticeText(notice.message, i18n.language);
        return (
          <Alert
            key={`${notice.code}:${index}`}
            type={notice.level === 'warning' ? 'warning' : 'error'}
            showIcon
            style={{ marginBottom: 16 }}
            message={title || description || t('agentCli.pluginNotice')}
            description={title ? description : undefined}
          />
        );
      })}

      <ProviderListSection
        sectionId={`agent-cli-${agent.id}-providers`}
        collapsed={collapsed}
        onCollapsedChange={setCollapsed}
        providerCount={providerListCount}
        visibleCount={visibleProviderCount}
        batch={batch}
        batchSelectableIds={batchSelectableIds}
        keyword={keyword}
        onKeywordChange={setKeyword}
        sortMode={sortMode}
        sortModes={PROVIDER_SORT_MODES_BASIC}
        onSortModeChange={setSortMode}
        dragDisabledBySort={dragSortEnabled && sortMode !== 'custom'}
        onBatchTest={batchTestEnabled ? handleBatchTestProviders : undefined}
        batchTesting={batchTestEnabled && batchTestingProviders}
        batchTestDisabled={
          batchTestEnabled
          && providers.filter((provider) => !provider.isDisabled).length === 0
        }
        batchTestDisabledReason={t('agentCli.batchTestNoProviders')}
        locateProviderId={appliedProvider?.id ?? ''}
        viewMode={viewMode}
        onViewModeChange={(mode: ProviderViewMode) => setViewMode(mode)}
        onOpenCommonConfig={commonConfigEnabled ? () => setCommonConfigOpen(true) : undefined}
        onAddProvider={openCreateModal}
        pluginCliKey={`agent:${agent.id}`}
        onPluginProviderChanged={() => loadAll(true)}
        emptyTextHint={
          <span>
            {t('agentCli.emptyHint')}
          </span>
        }
        hint={
          hintLines.length > 0 ? (
            <div>
              {hintLines.map((line, index) => (
                <div key={`${index}:${line}`}>{line}</div>
              ))}
            </div>
          ) : undefined
        }
        // The account card is also a member of `children`; the empty and
        // search-empty branches replace `children` wholesale, so a managed card
        // that only lived there would vanish exactly when it is the list's last
        // member.
        alwaysVisible={showManagedOfficialCard ? managedOfficialAccountsCard : undefined}
      >
        {listItems.length === 0 ? null : (
          <DndContext
            sensors={canDragProviders ? sensors : []}
            collisionDetection={closestCenter}
            onDragEnd={handleProviderDragEnd}
            modifiers={[viewMode === 'card' ? restrictToWindowEdges : restrictToVerticalAxis]}
          >
            <SortableContext
              items={sortableItemIds}
              strategy={viewMode === 'card' ? rectSortingStrategy : verticalListSortingStrategy}
            >
              {providerCollection}
            </SortableContext>
          </DndContext>
        )}
      </ProviderListSection>

      {promptEnabled ? (
        <div
          id={`agent-cli-${agent.id}-prompt`}
          data-sidebar-section="true"
          data-sidebar-title={t('common.prompt.title')}
        >
          <GlobalPromptSettings
            service={promptService}
            toolName={localizedName}
            promptFileName={promptInstructions}
            collapseKey={`agent-cli-prompt-${agent.id}`}
            onUpdated={() => loadAll(true)}
          />
        </div>
      ) : null}

      {sessionManagerEnabled ? (
        <div
          id={`agent-cli-${agent.id}-sessions`}
          data-sidebar-section="true"
          data-sidebar-title={t('sessionManager.title')}
          style={{ marginTop: 16 }}
        >
          <SessionManagerPanel tool={sessionTool} />
        </div>
      ) : null}

      {panels.some((panel) => panel.slot === 'agents') ? (
        <div style={{ marginTop: 16 }}>
          <PluginPanelSlot
            slot="agents"
            panels={panels}
            active
            theme={bridgeTheme}
            contextExtra={{ agentId: agent.id, cliKey: `agent:${agent.id}` }}
            installedPlugins={installedPlugins}
          />
        </div>
      ) : null}

      <AgentConfigPreviewModal
        open={previewOpen}
        onClose={() => setPreviewOpen(false)}
        files={previewFiles}
        loading={previewBusy}
      />

      <AgentProviderFormModal
        open={providerModal !== null}
        provider={providerModal?.provider ?? null}
        isCopy={providerModal?.isCopy === true}
        modelManagement={modelManagement}
        onCancel={() => setProviderModal(null)}
        onSubmit={handleSubmitProvider}
      />

      <ModelFormModal
        open={modelModal !== null && modelModalProvider !== null}
        isEdit={Boolean(modelModal?.modelId)}
        initialValues={modelModalInitialValues}
        existingIds={modelModalProvider?.models
          .map((model) => model.id)
          .filter((id) => id !== modelModal?.modelId) ?? []}
        showOptions={false}
        showVariants={false}
        showModalities={false}
        showInputTypes={false}
        showApi={false}
        showReasoning
        showThinkingLevelMap={false}
        showThinkingLevel={false}
        showOmpThinking={false}
        showCompat={false}
        showCost={false}
        showExtraParams={false}
        limitRequired={false}
        nameRequired={false}
        npmType={modelModalProvider ? agentModelNpmType(modelModalProvider.apiFormat) : undefined}
        toolName={localizedName}
        visibleCapabilities={AGENT_MODEL_CAPABILITIES}
        onCancel={() => setModelModal(null)}
        onSuccess={handleSaveAgentModel}
        onDuplicateId={() => message.error(t('agentCli.modelIdExists'))}
      />

      {fetchModelsProvider ? (
        <FetchModelsModal
          open
          providerId={fetchModelsProvider.id}
          providerName={fetchModelsProvider.name}
          baseUrl={fetchModelsProvider.baseUrl}
          apiKey={fetchModelsProvider.apiKey || undefined}
          sdkType={agentConnectivityNpmType(fetchModelsProvider.apiFormat)}
          existingModelIds={fetchModelsProvider.models.map((model) => model.id)}
          onCancel={() => setFetchModelsProviderId(null)}
          onSuccess={(result) => void handleFetchModelsApply(result)}
        />
      ) : null}

      <ProviderConnectivityTestModal
        open={connectivityInfo !== null}
        connectivityInfo={connectivityInfo}
        removableModelIds={connectivityInfo?.modelIds}
        onRemoveModels={handleRemoveConnectivityModels}
        onCancel={() => setConnectivityProviderId(null)}
      />

      <AgentOfficialAccountDetailsModal
        open={officialDetails !== null}
        account={officialDetails}
        onClose={() => setOfficialDetails(null)}
        onCopyToken={(kind) => {
          if (officialDetails) {
            void handleOfficialCopyToken(officialDetails, kind);
          }
        }}
      />

      <AgentCommonConfigModal
        open={commonConfigOpen}
        agentId={agent.id}
        onClose={() => setCommonConfigOpen(false)}
        onSaved={() => void loadAll(true)}
      />

      <SidebarSettingsModal
        open={settingsModalOpen}
        onClose={() => setSettingsModalOpen(false)}
        sidebarVisible={!sidebarHidden}
        onSidebarVisibleChange={(visible) => setSidebarHidden('agent_cli', !visible)}
      />
    </SectionSidebarLayout>
  );
};

/**
 * Label for the abnormal takeover states only. `takeover_applied` is the
 * normal case and carries no page-level line; `not_taken_over` never renders.
 */
function stateLabel(
  state: AgentTakeoverStatus['state'],
  t: (key: string) => string,
): string {
  switch (state) {
    case 'gateway_stopped':
      return t('agentCli.state.gatewayStopped');
    case 'outdated_origin':
      return t('agentCli.state.outdatedOrigin');
    case 'drifted':
      return t('agentCli.state.drifted');
    case 'restore_unavailable':
      return t('agentCli.state.restoreUnavailable');
    default:
      return '';
  }
}

export default PluginCliPage;
