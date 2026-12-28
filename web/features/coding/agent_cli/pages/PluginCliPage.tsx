import React from 'react';
import { Alert, App, Button, Space, Spin, Typography } from '@/ui';
import { DatabaseOutlined, FileTextOutlined, MessageOutlined, ReloadOutlined } from '@ant-design/icons';
import { useLocation } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import AgentConfigPreviewModal from '@/features/coding/agent_cli/components/AgentConfigPreviewModal';
import AgentCommonConfigModal from '@/features/coding/agent_cli/components/AgentCommonConfigModal';
import AgentDetectOfficialAccountCard from '@/features/coding/agent_cli/components/AgentDetectOfficialAccountCard';
import AgentOfficialAccountCard from '@/features/coding/agent_cli/components/AgentOfficialAccountCard';
import AgentOfficialAccountDetailsModal from '@/features/coding/agent_cli/components/AgentOfficialAccountDetailsModal';
import AgentOfficialLoginModal from '@/features/coding/agent_cli/components/AgentOfficialLoginModal';
import AgentPageNotices, {
  AgentHeaderHint,
  hasAgentHeaderHint,
} from '@/features/coding/agent_cli/components/AgentPageNotices';
import AgentProviderCollection from '@/features/coding/agent_cli/components/AgentProviderCollection';
import AgentProviderFormModal from '@/features/coding/agent_cli/components/AgentProviderFormModal';
import AgentProviderSection, {
  AGENT_PROVIDER_SORT_MODES,
} from '@/features/coding/agent_cli/components/AgentProviderSection';
import FetchModelsModal from '@/components/common/FetchModelsModal';
import ModelFormModal from '@/components/common/ModelFormModal';
import type { ModelFormCapability } from '@/components/common/ModelFormModal';
import ProviderConnectivityTestModal from '@/features/coding/shared/providerConnectivity/ProviderConnectivityTestModal';
import SectionSidebarLayout from '@/components/layout/SectionSidebarLayout/SectionSidebarLayout';
import SidebarSettingsModal, {
  SettingsSelectRow,
} from '@/components/common/SidebarSettingsModal';
import CodingPageHeader from '@/features/coding/shared/CodingPageHeader';
import {
  useProviderListSort,
  useProviderListViewPrefs,
  type ProviderViewMode,
} from '@/features/coding/shared/providerList';
import PluginPanelSlot from '@/features/coding/plugins/components/PluginPanelSlot';
import { usePluginBridgeTheme } from '@/features/coding/plugins/utils/pluginPageTheme';
import { SessionManagerPanel } from '@/features/coding/shared/sessionManager';
import { GlobalPromptSettings } from '@/features/coding/shared/prompt';
import { createAgentPromptApi } from '@/services/agentPromptApi';
import { useSettingsStore } from '@/stores/settingsStore';
import type { AntigravityProcessRestartMode } from '@/utils/antigravityProcessRestartMode';
import { agentModelNpmType, AGENT_REASONING_EFFORT_OPTIONS } from '../utils/agentModelForm';
import { localizedNoticeText } from '../utils/agentDiagnostics';
import { buildPluginSessionDetailPath, resolveAgentId } from '../utils/agentRoute';
import { useAgentCliData } from '../hooks/useAgentCliData';
import { useAgentProviderActions } from '../hooks/useAgentProviderActions';
import { useAgentModelManager } from '../hooks/useAgentModelManager';
import {
  OFFICIAL_ACCOUNT_CARD_ID,
  useAgentProviderCollection,
  type AgentProviderListItem,
} from '../hooks/useAgentProviderCollection';
import { useAgentProviderCardHandlers } from '../hooks/useAgentProviderCardHandlers';
import { useAgentPageView } from '../hooks/useAgentPageView';
import { useAgentFileActions } from '../hooks/useAgentFileActions';

const { Text } = Typography;

/**
 * Agent models only expose these two capabilities; the other two checkboxes
 * describe fields the runtime does not store.
 */
const AGENT_MODEL_CAPABILITIES: ModelFormCapability[] = ['reasoning', 'attachment'];

/** The shared model form's fixed shape for an agent model row. */
const AGENT_MODEL_MODAL_OPTIONS = {
  showOptions: false, showVariants: false, showModalities: false,
  showInputTypes: false, showApi: false, showReasoning: true,
  showThinkingLevelMap: false, showThinkingLevel: false, showOmpThinking: false,
  showCompat: false, showCost: false, showExtraParams: false,
  limitRequired: false, nameRequired: false,
} as const;

/** Provider hint block: trimmed, de-duplicated lines in a vertical stack. */
function renderHintLines(lines: string[]): React.ReactNode {
  return lines.length === 0
    ? undefined
    : <div>{lines.map((line, index) => <div key={`${index}:${line}`}>{line}</div>)}</div>;
}

/**
 * KeepAlive caches one component instance for the configured `/coding/agent`
 * path, so every plugin agent shares this shell. Reading the id from the
 * pathname and keying the body by it remounts every hook and every piece of
 * local state when the user switches agents: search words, sort mode, collapsed
 * sections, open modals, previews and detail drawers belong to one agent and
 * must not leak into its sibling.
 */
const PluginCliPage: React.FC = () => {
  const location = useLocation();
  const lastAgentIdRef = React.useRef('');
  // While another tab is active, `useLocation()` reports that tab's route and
  // `resolveAgentId` returns the last plugin id — so the hidden page's
  // agent-scoped services (prompt presets, model prefs) keep the same agent
  // instead of calling commands with `agent:` and firing a global "operation
  // failed" toast from the inactive page.
  const agentId = resolveAgentId(location.pathname, lastAgentIdRef.current);
  if (agentId) {
    lastAgentIdRef.current = agentId;
  }
  return <PluginCliPageBody key={agentId} agentId={agentId} />;
};

interface PluginCliPageBodyProps {
  agentId: string;
}

const PluginCliPageBody: React.FC<PluginCliPageBodyProps> = ({ agentId }) => {
  const { t, i18n } = useTranslation();
  const { message } = App.useApp();
  const promptService = React.useMemo(() => createAgentPromptApi(agentId), [agentId]);

  const {
    agent,
    providers,
    setProviders,
    status,
    setStatus,
    diagnostics,
    officialAccountIndex,
    setOfficialAccountIndex,
    panels,
    installedPlugins,
    loading,
    loadError,
    loadAll,
    configVersion,
    official,
    antigravityProcess,
  } = useAgentCliData(agentId);

  // Layered CLIs declare several writable rule files; the shared prompt UI
  // renders a target selector when more than one is declared.
  const promptTargetFiles = React.useMemo(
    () => agent?.library?.instructionTargets?.filter((path) => path.trim() !== '') ?? [],
    [agent],
  );

  const [commonConfigOpen, setCommonConfigOpen] = React.useState(false);
  const [settingsModalOpen, setSettingsModalOpen] = React.useState(false);
  const {
    sidebarHiddenByPage,
    setSidebarHidden,
    antigravityProcessRestartMode,
    setAntigravityProcessRestartMode,
  } = useSettingsStore();
  // One generic page serves every plugin agent, so they share the same
  // sidebar-visibility preference (key `agent_cli`).
  const sidebarHidden = sidebarHiddenByPage.agent_cli;
  const [savingAntigravityProcessRestartMode, setSavingAntigravityProcessRestartMode] =
    React.useState(false);
  // Only the native Antigravity managed-account driver owns `agy` processes.
  const antigravityProcessControlAvailable =
    agent?.capabilities?.officialAccounts?.mode === 'managed'
    && agent?.capabilities?.officialAccounts?.tool === 'antigravity';
  const handleAntigravityProcessRestartModeChange = async (
    mode: AntigravityProcessRestartMode,
  ) => {
    if (mode === antigravityProcessRestartMode) {
      return;
    }
    setSavingAntigravityProcessRestartMode(true);
    try {
      await setAntigravityProcessRestartMode(mode);
      // Name the chosen behaviour in the toast: the Select sits in a modal the
      // user is about to close, so this is the only confirmation they get.
      const confirmationKey =
        mode === 'auto'
          ? 'agentCli.officialAccounts.processRestartModeAutoSaved'
          : mode === 'off'
            ? 'agentCli.officialAccounts.processRestartModeOffSaved'
            : 'agentCli.officialAccounts.processRestartModePromptSaved';
      message.success(t(confirmationKey));
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    } finally {
      setSavingAntigravityProcessRestartMode(false);
    }
  };
  const [collapsed, setCollapsed] = React.useState(false);
  const [keyword, setKeyword] = React.useState('');
  // Sibling agents that declare the same `storage.providerScope` (the built-in
  // Antigravity App/CLI pair) share one provider-list preference key, so a
  // sort or layout change on one page is already in effect on the other. The
  // manifest loads asynchronously; until then the key is empty and the hooks
  // neither persist nor hydrate an empty key.
  const prefsKey = agent
    ? (agent.storage?.providerScope?.trim() || (agentId ? `agent:${agentId}` : ''))
    : '';
  const { sortMode: storedSortMode, setSortMode } = useProviderListSort(prefsKey);
  const { viewMode, setViewMode } = useProviderListViewPrefs(prefsKey);
  // `recent` is part of the shared preset but agent rows carry no last-used
  // timestamp; a stored mode outside this page's set falls back to custom.
  const sortMode = AGENT_PROVIDER_SORT_MODES.includes(storedSortMode) ? storedSortMode : 'custom';
  const bridgeTheme = usePluginBridgeTheme();

  // The apply/re-apply success toasts must mention the restart requirement,
  // and they are defined in the render body before the display-name section,
  // so resolve the name once next to the agent state it depends on.
  const localizedName = agent
    ? localizedNoticeText(agent.nameI18n, i18n.language) || agent.name
    : '';
  const {
    primaryFile,
    previewOpen,
    previewFiles,
    previewBusy,
    handleOpenPreview,
    closePreview,
    openPrimaryFileFolder,
  } = useAgentFileActions({ agentId, agent });

  // `full` moves model editing out of the provider dialog and onto the model
  // card section; the default `provider` keeps the historical layout.
  const modelManagement = agent?.capabilities?.models?.management === 'full';
  const providerActions = useAgentProviderActions({
    agentId,
    localizedName,
    providers,
    setStatus,
    loadAll,
    modelManagement,
    // After any config write the hook probes old Antigravity processes and
    // follows `antigravityProcessRestartMode`; it is inert for other agents.
    onAfterConfigApplied: antigravityProcess.notifyIfProcessesHoldStaleState,
  });
  const modelManager = useAgentModelManager({
    providers,
    updateProviderModels: providerActions.updateProviderModels,
  });

  const appliedProvider = React.useMemo(
    () => providers.find((provider) => provider.isApplied) ?? null,
    [providers],
  );
  const takeoverActive = Boolean(status && status.state !== 'not_taken_over');
  // `direct` says the current takeover wrote the provider's own endpoint; a
  // takeover without it routes through the local gateway.
  const statusDirect = status?.direct === true;
  const gatewayProxyActive = takeoverActive && !statusDirect;
  // The account card cannot answer a provider query, and leaving it in would
  // make "no matches" look like a list that still has a member.
  const showManagedOfficialCard = official.managedEnabled && keyword.trim() === '';
  const collection = useAgentProviderCollection({
    agentId,
    providers,
    setProviders,
    officialAccountIndex,
    setOfficialAccountIndex,
    showManagedOfficialCard,
    keyword,
    sortMode,
    loadAll,
  });

  const pageView = useAgentPageView({
    agent,
    status,
    diagnostics,
    localizedName,
    keyword,
  });
  // Search and non-custom sort modes bypass sort_index, so dragging would
  // persist a stale custom order; dnd is only enabled in custom mode with no
  // active search.
  const canDragProviders = pageView.dragSortEnabled
    && sortMode === 'custom'
    && keyword.trim() === ''
    && !collection.batch.selectionMode;
  const providerCardHandlers = useAgentProviderCardHandlers(providerActions, modelManager);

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

  const {
    localizedDescription,
    firstPromptTarget,
    promptEnabled,
    sessionTool,
    sessionManagerEnabled,
    warningDiagnostics,
    alertDiagnostics,
    takeoverWarning,
    hintLines,
    showDetectOfficialCard,
    previewConfigEnabled,
    commonConfigEnabled,
    batchTestEnabled,
    dragSortEnabled,
  } = pageView;

  const providerMode = agent.providers?.mode ?? 'gateway_only';
  const headerHintProps = {
    description: localizedDescription,
    language: i18n.language,
    takeoverWarning,
    warnings: warningDiagnostics,
  };
  // Only pass a hint when at least one line is non-empty; an empty hint would
  // still draw `CodingPageHeader.hint`'s left rule.
  const headerHint = hasAgentHeaderHint(headerHintProps)
    ? <AgentHeaderHint {...headerHintProps} />
    : undefined;

  const detectOfficialAccountsCard = (
    <AgentDetectOfficialAccountCard
      status={official.officialStatus}
      error={official.officialError}
      busy={official.officialBusy}
      collapsed={official.officialCollapsed}
      onToggleCollapsed={() => official.setOfficialCollapsed((current) => !current)}
      onRefresh={() => void official.handleRefreshOfficialAccounts()}
      viewMode={viewMode}
    />
  );

  /**
   * The managed account card is a sortable member of the collection, so it is
   * rendered through the same list assembly as the provider cards. `viewMode`
   * decides which of its two shapes it wears.
   */
  const managedOfficialAccountsCard = showManagedOfficialCard ? (
    <AgentOfficialAccountCard
      accounts={official.officialAccounts}
      loading={official.officialAccountsLoading}
      error={official.officialAccountsError}
      isOfficialActive={!takeoverActive}
      gatewayProxyActive={gatewayProxyActive}
      canRestoreOfficial={status?.canRestoreDirect === true}
      applyingOfficial={providerActions.unapplyBusy}
      takeoverBusy={providerActions.takeoverBusy}
      onApplyOfficial={() => void providerActions.handleApplyOfficial()}
      oauthPending={official.officialOauthPending}
      pending={official.officialPending}
      sortableId={OFFICIAL_ACCOUNT_CARD_ID}
      dragDisabled={!canDragProviders}
      viewMode={viewMode}
      loginAvailable={official.managedLoginAvailable}
      onLogin={() => void official.handleOfficialLogin()}
      onSaveCurrent={() => void official.handleOfficialSaveCurrent()}
      onApply={(account) => void official.handleOfficialApply(account)}
      onDelete={(account) => official.handleOfficialDelete(account)}
      onRefresh={(account) => void official.handleOfficialRefresh(account)}
      onViewDetails={(account) => official.handleOfficialViewDetails(account)}
      onRetry={() => void official.loadManagedOfficialAccounts(agent)}
    />
  ) : null;

  const listItems: AgentProviderListItem[] = showDetectOfficialCard
    ? [{ kind: 'detect-official' }, ...collection.listItems]
    : collection.listItems;
  const officialMemberCount =
    (showDetectOfficialCard ? 1 : 0) + (showManagedOfficialCard ? 1 : 0);
  const providerListCount = providers.length + officialMemberCount;
  const visibleProviderCount = collection.filteredProviders.length + officialMemberCount;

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
        configPath={
          agent.storage?.kind === 'rootDir'
            ? agent.storage.rootDir ?? primaryFile?.path ?? '—'
            : primaryFile?.path ?? '—'
        }
        configPathKind={agent.storage?.kind === 'rootDir' ? 'directory' : 'file'}
        onPreviewConfig={previewConfigEnabled ? () => void handleOpenPreview() : undefined}
        onOpenFolder={primaryFile ? openPrimaryFileFolder : undefined}
        onRefresh={() => void loadAll()}
        onMoreOptions={() => setSettingsModalOpen(true)}
        hint={headerHint}
        extraActions={
          <Space size="small">
            <Text type="secondary" style={{ fontSize: 12 }}>
              v{agent.version} · {agent.source === 'builtin' ? t('agentCli.sourceBuiltin') : t('agentCli.sourcePlugin')}
            </Text>
            {antigravityProcessControlAvailable && antigravityProcess.desktopInstalled && (
              <Button
                type="text"
                size="small"
                icon={<ReloadOutlined />}
                onClick={() => void antigravityProcess.triggerManualRestart()}
                loading={antigravityProcess.manualRestarting}
                style={{ padding: 0, fontSize: 12 }}
              >
                {t('agentCli.antigravityProcess.manualRestart')}
              </Button>
            )}
          </Space>
        }
      />

      <AgentPageNotices
        language={i18n.language}
        errors={alertDiagnostics}
        agentEnabled={agent.enabled}
      />

      <AgentProviderSection
        agentId={agent.id}
        collapsed={collapsed}
        onCollapsedChange={setCollapsed}
        providerCount={providerListCount}
        visibleCount={visibleProviderCount}
        batch={collection.batch}
        batchSelectableIds={collection.batchSelectableIds}
        keyword={keyword}
        onKeywordChange={setKeyword}
        sortMode={sortMode}
        onSortModeChange={setSortMode}
        dragSortEnabled={dragSortEnabled}
        onBatchTest={batchTestEnabled ? providerActions.handleBatchTestProviders : undefined}
        batchTesting={batchTestEnabled && providerActions.batchTestingProviders}
        batchTestDisabled={batchTestEnabled && providers.filter((provider) => !provider.isDisabled).length === 0}
        batchTestDisabledReason={t('agentCli.batchTestNoProviders')}
        // `multi_catalog` has no single applied provider, so the locate
        // action would always answer "nothing applied"; omit it entirely.
        locateProviderId={providerMode === 'multi_catalog'
          ? undefined
          : (appliedProvider?.id ?? '')}
        viewMode={viewMode}
        onViewModeChange={(mode: ProviderViewMode) => setViewMode(mode)}
        onOpenCommonConfig={commonConfigEnabled ? () => setCommonConfigOpen(true) : undefined}
        onAddProvider={providerActions.openCreateModal}
        onPluginProviderChanged={() => void loadAll(true)}
        emptyTextHint={<span>{t('agentCli.emptyHint')}</span>}
        hint={renderHintLines(hintLines)}
        alwaysVisible={showManagedOfficialCard ? managedOfficialAccountsCard : undefined}
        canDragProviders={canDragProviders}
        sortableItemIds={collection.sortableItemIds}
        onDragEnd={(event) => void collection.handleProviderDragEnd(event)}
        hasItems={listItems.length > 0}
      >
        <AgentProviderCollection
          items={listItems} viewMode={viewMode}
          cardStyle={agent.ui.cardStyle} supportsModelFetch={agent.ui.supportsModelFetch}
          modelManagement={modelManagement}
          providerMode={providerMode}
          gatewayProtocol={agent.gateway.protocol}
          statusDirect={statusDirect}
          gatewayRunning={status?.gatewayRunning === true}
          localizedToolName={localizedName}
          takeoverActive={takeoverActive}
          canDragProviders={canDragProviders} batch={collection.batch}
          busyProviderId={providerActions.busyProviderId}
          applyingProviderId={providerActions.applyingProviderId}
          takeoverBusy={providerActions.takeoverBusy}
          modelSelectionProviderId={modelManager.modelSelectionProviderId}
          selectedModelIdsByProvider={modelManager.selectedModelIdsByProvider}
          handlers={providerCardHandlers}
          detectOfficialCard={detectOfficialAccountsCard}
          managedOfficialCard={managedOfficialAccountsCard}
        />
      </AgentProviderSection>

      {promptEnabled ? (
        <div
          id={`agent-cli-${agent.id}-prompt`}
          data-sidebar-section="true"
          data-sidebar-title={t('common.prompt.title')}
        >
          <GlobalPromptSettings
            service={promptService}
            toolName={localizedName}
            promptFileName={firstPromptTarget}
            collapseKey={`agent-cli-prompt-${agent.id}`}
            refreshKey={configVersion}
            onUpdated={() => void loadAll(true)}
            targetFileOptions={
              promptTargetFiles.length > 1
                ? promptTargetFiles.map((path) => ({ value: path, label: path }))
                : undefined
            }
            defaultTargetFile={promptTargetFiles[0]}
          />
        </div>
      ) : null}

      {sessionManagerEnabled && sessionTool ? (
        <div
          id={`agent-cli-${agent.id}-sessions`}
          data-sidebar-section="true"
          data-sidebar-title={t('sessionManager.title')}
          style={{ marginTop: 16 }}
        >
          <SessionManagerPanel
            tool={sessionTool}
            // The backend rejects every write for `agent:*`; a manifest's
            // `sessions.readOnly: false` must not expose failing actions.
            readOnly
            detailPathBuilder={(session) => buildPluginSessionDetailPath(agent.id, session.sourcePath)}
          />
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
        onClose={closePreview}
        files={previewFiles}
        loading={previewBusy}
      />

      <AgentProviderFormModal
        open={providerActions.providerModal !== null}
        provider={providerActions.providerModal?.provider ?? null}
        isCopy={providerActions.providerModal?.isCopy === true}
        modelManagement={modelManagement}
        providerMode={providerMode}
        gatewayProtocol={agent.gateway.protocol}
        localizedToolName={localizedName}
        onCancel={providerActions.closeProviderModal}
        onSubmit={providerActions.handleSubmitProvider}
      />

      <ModelFormModal
        open={modelManager.modelModal !== null && modelManager.modelModalProvider !== null}
        isEdit={Boolean(modelManager.modelModal?.modelId)}
        initialValues={modelManager.modelModalInitialValues}
        existingIds={modelManager.modelModalProvider?.models
          .map((model) => model.id)
          .filter((id) => id !== modelManager.modelModal?.modelId) ?? []}
        {...AGENT_MODEL_MODAL_OPTIONS}
        npmType={modelManager.modelModalProvider
          ? agentModelNpmType(modelManager.modelModalProvider.apiFormat)
          : undefined}
        toolName={localizedName}
        visibleCapabilities={AGENT_MODEL_CAPABILITIES}
        showReasoningEfforts={modelManagement}
        showDefaultEffort={modelManagement}
        reasoningEffortOptions={AGENT_REASONING_EFFORT_OPTIONS}
        messageOverrides={{
          reasoningEfforts: t('agentCli.model.reasoningEfforts'),
          reasoningEffortsHint: t('agentCli.model.reasoningEffortsHint'),
          reasoningEffortsPlaceholder: t('agentCli.model.reasoningEffortsPlaceholder'),
          defaultEffort: t('agentCli.model.defaultEffort'),
          defaultEffortHint: t('agentCli.model.defaultEffortHint'),
          defaultEffortPlaceholder: t('agentCli.model.defaultEffortPlaceholder'),
        }}
        onCancel={modelManager.closeModelModal}
        onSuccess={modelManager.handleSaveAgentModel}
        onDuplicateId={() => message.error(t('agentCli.modelIdExists'))}
      />

      {modelManager.fetchModelsProvider ? (
        <FetchModelsModal
          open
          providerId={modelManager.fetchModelsProvider.id}
          providerName={modelManager.fetchModelsProvider.name}
          baseUrl={modelManager.fetchModelsProvider.baseUrl}
          apiKey={modelManager.fetchModelsProvider.apiKey || undefined}
          sdkType={agentModelNpmType(modelManager.fetchModelsProvider.apiFormat)}
          existingModelIds={modelManager.fetchModelsProvider.models.map((model) => model.id)}
          onCancel={modelManager.closeFetchModels}
          onSuccess={(result) => void modelManager.handleFetchModelsApply(result)}
        />
      ) : null}

      <ProviderConnectivityTestModal
        open={modelManager.connectivityInfo !== null}
        connectivityInfo={modelManager.connectivityInfo}
        removableModelIds={modelManager.connectivityInfo?.modelIds}
        onRemoveModels={modelManager.handleRemoveConnectivityModels}
        onCancel={modelManager.closeModelTest}
      />

      <AgentOfficialAccountDetailsModal
        open={official.officialDetails !== null}
        account={official.officialDetails}
        onClose={() => official.setOfficialDetails(null)}
        onCopyToken={(kind) => {
          if (official.officialDetails) {
            void official.handleOfficialCopyToken(official.officialDetails, kind);
          }
        }}
        onUpdateMeta={(note, planType) => {
          if (official.officialDetails) {
            void official.handleOfficialUpdateMeta(official.officialDetails, note, planType);
          }
        }}
        savingMeta={official.officialMetaSaving}
      />

      <AgentOfficialLoginModal
        open={official.officialLoginOpen}
        session={official.officialLoginSession}
        remainingSeconds={official.officialLoginRemainingSeconds}
        submitting={official.officialLoginSubmitting}
        error={official.officialLoginError}
        onCancel={official.handleOfficialLoginCancel}
        onSubmit={(value) => void official.handleOfficialLoginSubmit(value)}
        onReopen={() => void official.handleOfficialLoginReopen()}
        onDetectClipboard={official.handleOfficialLoginDetectClipboard}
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
      >
        {antigravityProcessControlAvailable ? (
          <SettingsSelectRow
            title={t('agentCli.officialAccounts.processRestartMode')}
            hint={t('agentCli.officialAccounts.processRestartModeHint')}
            value={antigravityProcessRestartMode}
            disabled={savingAntigravityProcessRestartMode}
            selectWidth={220}
            options={[
              {
                value: 'prompt',
                label: t('agentCli.officialAccounts.processRestartModePrompt'),
              },
              {
                value: 'auto',
                label: t('agentCli.officialAccounts.processRestartModeAuto'),
              },
              {
                value: 'off',
                label: t('agentCli.officialAccounts.processRestartModeOff'),
              },
            ]}
            onChange={(mode) => {
              void handleAntigravityProcessRestartModeChange(
                mode as AntigravityProcessRestartMode,
              );
            }}
          />
        ) : null}
      </SidebarSettingsModal>
    </SectionSidebarLayout>
  );
};

export default PluginCliPage;
