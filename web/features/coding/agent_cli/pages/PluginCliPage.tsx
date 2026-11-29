import React from 'react';
import {
  Alert,
  App,
  Button,
  Form,
  Input,
  Modal,
  Select,
  Space,
  Spin,
  Switch,
  Tag,
  Typography,
} from 'antd';
import { SyncOutlined, ThunderboltOutlined } from '@ant-design/icons';
import { revealItemInDir } from '@tauri-apps/plugin-opener';
import { useLocation } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import { listInstalledPlugins, listPluginPanels } from '@/services';
import {
  applyAgentProvider,
  createAgentProvider,
  deleteAgentProvider,
  diagnoseAgent,
  fetchAgentProviderModels,
  getAgentTakeoverStatus,
  listAgentProviders,
  listPluginAgents,
  restoreAgentDirect,
  setAgentProviderDisabled,
  setPluginAgentEnabled,
  testAgentProviderConnectivity,
  updateAgentProvider,
  type AgentApiFormat,
  type AgentCliInfo,
  type AgentDiagnosticNotice,
  type AgentLocalizedText,
  type AgentModel,
  type AgentProvider,
  type AgentProviderInput,
  type AgentTakeoverStatus,
} from '@/services/pluginAgentsApi';
import { syncPluginCliProviderModels } from '@/services/pluginsApi';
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
} from '@/features/coding/shared/providerCardView';
import {
  ClaudeStyleCard,
  CodexStyleCard,
  OpenCodeStyleCard,
  type ProviderCardActions,
  type ProviderCardModel,
  type ProviderCardModels,
  type ProviderCardState,
} from '@/features/coding/shared/providerCardVariants';
import PluginPanelSlot from '@/features/coding/plugins/components/PluginPanelSlot';
import { usePluginBridgeTheme } from '@/features/coding/plugins/utils/pluginPageTheme';

const { Text } = Typography;

const AGENT_ROUTE_PREFIX = '/coding/agent/';

function agentIdFromPathname(pathname: string): string {
  if (!pathname.startsWith(AGENT_ROUTE_PREFIX)) {
    return '';
  }
  const raw = pathname.slice(AGENT_ROUTE_PREFIX.length).split('/')[0];
  try {
    return decodeURIComponent(raw);
  } catch {
    return raw;
  }
}

function parseModelIds(value: string): string[] {
  const seen = new Set<string>();
  for (const line of value.split(/\r?\n/)) {
    const id = line.trim();
    if (id) {
      seen.add(id);
    }
  }
  return [...seen];
}

interface ProviderModalState {
  provider?: AgentProvider;
}

interface AgentProviderFormValues {
  name: string;
  baseUrl: string;
  apiKey: string;
  apiFormat: AgentApiFormat;
  defaultModel?: string;
  modelIds: string;
}

const API_FORMAT_VALUES: AgentApiFormat[] = [
  'openai_chat',
  'openai_responses',
  'anthropic',
  'gemini',
];

function localizedNoticeText(
  value: AgentLocalizedText | undefined,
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
  const agentId = React.useMemo(
    () => agentIdFromPathname(location.pathname),
    [location.pathname],
  );

  const [agent, setAgent] = React.useState<AgentCliInfo | null>(null);
  const [providers, setProviders] = React.useState<AgentProvider[]>([]);
  const [status, setStatus] = React.useState<AgentTakeoverStatus | null>(null);
  const [diagnostics, setDiagnostics] = React.useState<AgentDiagnosticNotice[]>([]);
  const [loading, setLoading] = React.useState(true);
  const [loadError, setLoadError] = React.useState('');
  const [busyProviderId, setBusyProviderId] = React.useState<string | null>(null);
  const [restoreBusy, setRestoreBusy] = React.useState(false);
  const [toggleBusy, setToggleBusy] = React.useState(false);
  const [providerModal, setProviderModal] = React.useState<ProviderModalState | null>(null);
  const [submitBusy, setSubmitBusy] = React.useState(false);
  const [collapsed, setCollapsed] = React.useState(false);
  const [keyword, setKeyword] = React.useState('');
  const [sortMode, setSortMode] = React.useState<ProviderSortMode>('custom');
  const { viewMode, setViewMode } = useProviderListViewPrefs(`agent:${agentId}`);
  const [form] = Form.useForm<AgentProviderFormValues>();
  const [panels, setPanels] = React.useState<Awaited<ReturnType<typeof listPluginPanels>>>([]);
  const [installedPlugins, setInstalledPlugins] = React.useState<
    Awaited<ReturnType<typeof listInstalledPlugins>>
  >([]);
  const bridgeTheme = usePluginBridgeTheme();

  const appliedProvider = React.useMemo(
    () => providers.find((provider) => provider.isApplied) ?? null,
    [providers],
  );
  const takeoverActive = Boolean(status && status.state !== 'not_taken_over');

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
      const [nextProviders, nextStatus, nextPanels, nextPlugins, nextDiagnostics] =
        await Promise.all([
          listAgentProviders(agentId),
          getAgentTakeoverStatus(agentId),
          listPluginPanels().catch(() => []),
          listInstalledPlugins().catch(() => []),
          nextAgent ? diagnoseAgent(agentId).catch(() => []) : Promise.resolve([]),
        ]);
      setProviders(nextProviders);
      setStatus(nextStatus);
      setPanels(nextPanels);
      setInstalledPlugins(nextPlugins);
      setDiagnostics(nextDiagnostics);
    } catch (error) {
      setLoadError(error instanceof Error ? error.message : String(error));
    } finally {
      setLoading(false);
    }
  }, [agentId, t]);

  React.useEffect(() => {
    void loadAll();
  }, [loadAll]);

  const filteredProviders = React.useMemo(() => {
    const matched = filterProviderItems(providers, keyword, (provider) => [
      provider.name,
      provider.baseUrl,
      provider.defaultModel,
    ]);
    return sortProviderItems(matched, sortMode, {
      name: (provider) => provider.name,
      createdAt: (provider) => String(provider.sortIndex),
    });
  }, [keyword, providers, sortMode]);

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

  const openCreateModal = () => {
    setProviderModal({});
  };

  const openEditModal = (provider: AgentProvider) => {
    setProviderModal({ provider });
  };

  React.useEffect(() => {
    if (!providerModal) {
      return;
    }
    const provider = providerModal.provider;
    form.setFieldsValue({
      name: provider?.name ?? '',
      baseUrl: provider?.baseUrl ?? '',
      apiKey: provider?.apiKey ?? '',
      apiFormat: provider?.apiFormat ?? 'openai_chat',
      defaultModel: provider?.defaultModel || undefined,
      modelIds: provider?.models.map((model) => model.id).join('\n') ?? '',
    });
  }, [form, providerModal]);

  const watchedModelIds = Form.useWatch('modelIds', form) ?? '';
  const modelOptions = React.useMemo(
    () => parseModelIds(watchedModelIds).map((id) => ({ value: id, label: id })),
    [watchedModelIds],
  );
  const apiFormatOptions = React.useMemo(
    () => API_FORMAT_VALUES.map((value) => ({
      value,
      label: t(`agentCli.apiFormatOptions.${value}`),
    })),
    [t],
  );

  /**
   * A fetch/sync action rewrites the stored row; while the edit dialog is open
   * its textarea and default-model picker have to follow, otherwise the next
   * save writes the stale list straight back.
   */
  const refreshProviderModal = React.useCallback(async (providerId: string) => {
    if (providerModal?.provider?.id !== providerId) {
      return;
    }
    const nextProviders = await listAgentProviders(agentId);
    const updated = nextProviders.find((provider) => provider.id === providerId);
    if (updated) {
      setProviderModal({ provider: updated });
    }
  }, [agentId, providerModal]);

  const handleSubmitProvider = async () => {
    if (!providerModal) {
      return;
    }
    const values = await form.validateFields();
    const ids = parseModelIds(values.modelIds);
    const existing = providerModal.provider;
    const input: AgentProviderInput = {
      name: values.name.trim(),
      baseUrl: values.baseUrl.trim(),
      apiKey: values.apiKey.trim(),
      apiFormat: values.apiFormat,
      defaultModel: values.defaultModel ?? ids[0] ?? '',
      models: ids.map<AgentModel>((id) => {
        const known = existing?.models.find((model) => model.id === id);
        return known ?? {
          id,
          name: id,
          maxContextTokens: null,
          maxOutputTokens: null,
          supportsImages: false,
          supportsThinking: false,
        };
      }),
    };
    setSubmitBusy(true);
    try {
      const saved = existing
        ? await updateAgentProvider(agentId, existing.id, input)
        : await createAgentProvider(agentId, input);
      message.success(t('agentCli.saved'));
      setProviderModal(null);
      // The app's config still points at the old model; re-engage so the
      // takeover reflects the edit without a second manual click.
      if (
        existing?.isApplied
        && takeoverActive
        && saved.defaultModel !== existing.defaultModel
      ) {
        const nextStatus = await applyAgentProvider(agentId, saved.id);
        setStatus(nextStatus);
        message.success(t('agentCli.reappliedNotice'));
      }
      await loadAll(true);
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    } finally {
      setSubmitBusy(false);
    }
  };

  const updateProviderModels = async (
    provider: AgentProvider,
    models: AgentModel[],
    defaultModel?: string,
  ) => {
    await updateAgentProvider(agentId, provider.id, {
      name: provider.name,
      baseUrl: provider.baseUrl,
      apiKey: provider.apiKey,
      apiFormat: provider.apiFormat,
      defaultModel: defaultModel ?? provider.defaultModel,
      models,
    });
    await loadAll(true);
  };

  const handleApply = async (provider: AgentProvider) => {
    setBusyProviderId(provider.id);
    try {
      const next = await applyAgentProvider(agentId, provider.id);
      setStatus(next);
      message.success(t('agentCli.appliedNotice'));
      await loadAll(true);
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyProviderId(null);
    }
  };

  const handleRestore = async () => {
    setRestoreBusy(true);
    try {
      const next = await restoreAgentDirect(agentId);
      setStatus(next);
      message.success(t('agentCli.restoredNotice'));
      await loadAll(true);
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    } finally {
      setRestoreBusy(false);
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
      await refreshProviderModal(provider.id);
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyProviderId(null);
    }
  };

  const handleFetchModels = async (provider: AgentProvider) => {
    setBusyProviderId(provider.id);
    try {
      const fetched = await fetchAgentProviderModels(agentId, provider.id);
      if (fetched.length === 0) {
        message.warning(t('agentCli.fetchEmpty'));
        return;
      }
      await updateProviderModels(provider, fetched, provider.defaultModel || fetched[0]?.id);
      await refreshProviderModal(provider.id);
      message.success(t('agentCli.fetchSuccess', { count: fetched.length }));
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyProviderId(null);
    }
  };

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

  const handleToggleAgentEnabled = async (enabled: boolean) => {
    setToggleBusy(true);
    try {
      await setPluginAgentEnabled(agentId, enabled);
      await loadAll(true);
    } catch (error) {
      message.error(error instanceof Error ? error.message : String(error));
    } finally {
      setToggleBusy(false);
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
    meta: [
      { kind: 'code', value: provider.defaultModel || t('common.notSet') },
      { kind: 'text', label: 'API Key', value: '••••' },
    ],
  });

  const buildCardState = (provider: AgentProvider): ProviderCardState => ({
    isDisabled: provider.isDisabled,
    onToggleDisabled: (enabled) => void handleToggleDisabled(provider, enabled),
    pluginBadge: provider.pluginProviderId
      ? { label: t('plugins.kind.provider'), providerId: provider.pluginProviderId }
      : undefined,
    dimmed: provider.isDisabled,
    accent: provider.isApplied ? 'applied' : undefined,
    selectable: batch.selectionMode && batch.isSelectable(provider.id),
    selected: batch.selectedIds.has(provider.id),
    onSelectChange: (checked) => batch.toggleSelect(provider.id, checked),
    selectDisabledReason:
      batch.selectionMode && provider.isApplied
        ? t('agentCli.appliedCannotBatchDelete')
        : undefined,
  });

  const buildCardActions = (provider: AgentProvider): ProviderCardActions => ({
    onEdit: () => openEditModal(provider),
    onDelete: () => handleDelete(provider),
    deleteDisabledReason: provider.isApplied ? t('agentCli.deleteApplied') : undefined,
    onSyncPluginModels: provider.pluginProviderId
      ? () => void handleSyncPluginModels(provider)
      : undefined,
    onFetchModels: agent?.ui.supportsModelFetch
      ? () => void handleFetchModels(provider)
      : undefined,
    onTestConnectivity: () => void handleTestConnectivity(provider),
    primaryAction: {
      label: takeoverActive && provider.isApplied
        ? t('agentCli.restoreDirect')
        : t('agentCli.apply'),
      onClick: () => (takeoverActive && provider.isApplied
        ? void handleRestore()
        : void handleApply(provider)),
      loading: busyProviderId === provider.id || restoreBusy,
      disabled: provider.isDisabled,
      disabledReason: provider.isDisabled ? t('agentCli.disabled') : undefined,
      locked: provider.isDisabled,
    },
  });

  const buildModelSection = (provider: AgentProvider): ProviderCardModels => ({
    models: provider.models.map((model) => ({
      id: model.id,
      name: model.name,
      contextLimit: model.maxContextTokens ?? undefined,
      outputLimit: model.maxOutputTokens ?? undefined,
      isPrimary: model.id === provider.defaultModel,
    })),
    onSetPrimaryModel: (modelId) => {
      const models = provider.models;
      void updateProviderModels(provider, models, modelId);
    },
    onFetchModels: agent?.ui.supportsModelFetch
      ? () => void handleFetchModels(provider)
      : undefined,
    fetchDisabled: provider.isDisabled,
    fetchDisabledTooltip: provider.isDisabled ? t('agentCli.disabled') : undefined,
    aboveList: (
      <Button
        size="small"
        icon={<ThunderboltOutlined />}
        loading={busyProviderId === provider.id}
        disabled={provider.isDisabled}
        onClick={() => void handleTestConnectivity(provider)}
      >
        {t('agentCli.testConnectivity')}
      </Button>
    ),
    onAddModel: () => openEditModal(provider),
    onEditModel: () => openEditModal(provider),
    onDeleteModel: (modelId) => {
      const models = provider.models.filter((model) => model.id !== modelId);
      void updateProviderModels(
        provider,
        models,
        provider.defaultModel === modelId ? models[0]?.id : provider.defaultModel,
      );
    },
  });

  const renderListCard = (provider: AgentProvider) => {
    const sharedProps = {
      provider: buildCardModel(provider),
      providerState: buildCardState(provider),
      actions: buildCardActions(provider),
      modelSection: buildModelSection(provider),
      nameTags: (
        <>
          {provider.isApplied ? <Tag color="blue">{t('agentCli.applied')}</Tag> : null}
          {provider.isDisabled ? <Tag>{t('agentCli.disabled')}</Tag> : null}
        </>
      ),
    };
    if (agent?.ui.cardStyle === 'claude') {
      return <ClaudeStyleCard {...sharedProps} />;
    }
    if (agent?.ui.cardStyle === 'opencode') {
      return <OpenCodeStyleCard {...sharedProps} />;
    }
    return <CodexStyleCard {...sharedProps} />;
  };

  const renderCompactCard = (provider: AgentProvider) => (
    <ProviderCompactCard
      provider={buildCardModel(provider)}
      providerState={{ ...buildCardState(provider), sortableId: provider.id }}
      actions={buildCardActions(provider)}
      nameTags={provider.isApplied ? <Tag color="blue">{t('agentCli.applied')}</Tag> : null}
      subtitle={[{ label: t('agentCli.defaultModel'), value: provider.defaultModel || '—' }]}
      extraMenuItems={[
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
    />
  );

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

  return (
    <div style={{ padding: '0 16px 24px' }}>
      <CodingPageHeader
        title={agent.name}
        configPath={primaryFile?.path ?? '—'}
        configPathKind="file"
        onOpenFolder={primaryFile ? openPrimaryFileFolder : undefined}
        onRefresh={() => void loadAll()}
        extraActions={
          <>
            <Text type="secondary" style={{ fontSize: 12 }}>
              v{agent.version} · {agent.source === 'builtin' ? t('agentCli.sourceBuiltin') : t('agentCli.sourcePlugin')}
            </Text>
            <Switch
              size="small"
              checked={agent.enabled}
              loading={toggleBusy}
              onChange={(enabled) => void handleToggleAgentEnabled(enabled)}
            />
          </>
        }
      />

      {agent.description ? (
        <Text type="secondary" style={{ display: 'block', marginBottom: 12 }}>
          {agent.description}
        </Text>
      ) : null}

      {agent.notice ? (
        <Alert
          type="info"
          showIcon
          style={{ marginBottom: 12 }}
          message={t('agentCli.pluginNotice')}
          description={agent.notice}
        />
      ) : null}

      {!agent.enabled ? (
        <Alert type="warning" showIcon style={{ marginBottom: 12 }} message={t('agentCli.disabled')} />
      ) : null}

      {diagnostics.map((notice, index) => {
        const title = localizedNoticeText(notice.title, i18n.language);
        const description = localizedNoticeText(notice.message, i18n.language);
        return (
          <Alert
            key={`${notice.code}:${index}`}
            type={notice.level === 'warning' ? 'warning' : notice.level === 'error' ? 'error' : 'info'}
            showIcon
            style={{ marginBottom: 8 }}
            message={title || description || t('agentCli.pluginNotice')}
            description={title ? description : undefined}
          />
        );
      })}

      {takeoverActive && status ? (
        <Alert
          type={status.state === 'takeover_applied' ? 'success' : 'warning'}
          showIcon
          style={{ marginBottom: 12 }}
          message={stateLabel(status.state, t)}
          description={[
            status.baseOrigin ? `${t('agentCli.gatewayOrigin')}: ${status.baseOrigin}` : '',
            status.model ? `${t('agentCli.defaultModel')}: ${status.model}` : '',
            status.message ?? '',
          ].filter(Boolean).join(' · ')}
          action={
            status.canRestoreDirect ? (
              <Button size="small" loading={restoreBusy} onClick={() => void handleRestore()}>
                {t('agentCli.restoreDirect')}
              </Button>
            ) : undefined
          }
        />
      ) : null}

      <ProviderListSection
        sectionId={`agent-cli-${agent.id}-providers`}
        collapsed={collapsed}
        onCollapsedChange={setCollapsed}
        providerCount={providers.length}
        visibleCount={filteredProviders.length}
        batch={batch}
        batchSelectableIds={batchSelectableIds}
        keyword={keyword}
        onKeywordChange={setKeyword}
        sortMode={sortMode}
        sortModes={PROVIDER_SORT_MODES_BASIC}
        onSortModeChange={setSortMode}
        locateProviderId={appliedProvider?.id ?? ''}
        viewMode={viewMode}
        onViewModeChange={(mode: ProviderViewMode) => setViewMode(mode)}
        onAddProvider={openCreateModal}
        pluginCliKey={`agent:${agent.id}`}
        onPluginProviderChanged={() => loadAll(true)}
        emptyTextHint={
          <span>
            {t('agentCli.emptyHint')}
          </span>
        }
        hint={
          <div>
            {t('agentCli.providerHint')}
          </div>
        }
        footer={
          <Space wrap>
            <Text type="secondary" style={{ fontSize: 12 }}>
              {t('agentCli.gatewayProtocol')}: {agent.gateway.protocol}
            </Text>
            {agent.gateway.usageGroup ? (
              <Text type="secondary" style={{ fontSize: 12 }}>
                {t('agentCli.usageGroup')}: {agent.gateway.usageGroup}
              </Text>
            ) : null}
          </Space>
        }
      >
        {filteredProviders.length === 0 ? null : viewMode === 'card' ? (
          <ProviderCardGrid
            items={filteredProviders}
            getKey={(provider) => provider.id}
            renderItem={renderCompactCard}
          />
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
            {filteredProviders.map((provider) => (
              <React.Fragment key={provider.id}>
                {renderListCard(provider)}
              </React.Fragment>
            ))}
          </div>
        )}
      </ProviderListSection>

      <div style={{ marginTop: 16 }}>
        <Text strong>{t('agentCli.filesTitle')}</Text>
        <div style={{ marginTop: 8, display: 'flex', flexDirection: 'column', gap: 6 }}>
          {agent.files.map((file) => (
            <Space key={file.id} size={8}>
              <Tag color={file.exists ? 'green' : 'default'}>
                {file.exists ? t('agentCli.fileExists') : t('agentCli.fileMissing')}
              </Tag>
              <Text code style={{ fontSize: 12 }}>{file.path}</Text>
              <Text type="secondary" style={{ fontSize: 12 }}>{file.format}</Text>
            </Space>
          ))}
        </div>
      </div>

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

      <Modal
        open={providerModal !== null}
        title={providerModal?.provider ? t('agentCli.editProvider') : t('agentCli.addProvider')}
        okText={t('common.save')}
        cancelText={t('common.cancel')}
        confirmLoading={submitBusy}
        onOk={() => void handleSubmitProvider()}
        onCancel={() => setProviderModal(null)}
        destroyOnHidden
        forceRender
      >
        <Form form={form} layout="vertical">
          <Form.Item
            name="name"
            label={t('agentCli.providerName')}
            rules={[{ required: true, message: t('agentCli.providerNameRequired') }]}
          >
            <Input placeholder={t('agentCli.namePlaceholder')} />
          </Form.Item>
          <Form.Item
            name="baseUrl"
            label={t('agentCli.baseUrl')}
            rules={[{ required: true, message: t('agentCli.baseUrlRequired') }]}
          >
            <Input placeholder={t('agentCli.baseUrlPlaceholder')} />
          </Form.Item>
          <Form.Item name="apiKey" label={t('agentCli.apiKey')}>
            <Input.Password autoComplete="off" />
          </Form.Item>
          <Form.Item
            name="apiFormat"
            label={t('agentCli.apiFormat')}
            rules={[{ required: true }]}
          >
            <Select options={apiFormatOptions} />
          </Form.Item>
          <Form.Item
            name="modelIds"
            label={t('agentCli.models')}
            extra={t('agentCli.modelsHint')}
          >
            <Input.TextArea rows={6} placeholder={t('agentCli.modelsPlaceholder')} />
          </Form.Item>
          <Form.Item name="defaultModel" label={t('agentCli.defaultModel')}>
            <Select
              allowClear
              placeholder={t('agentCli.defaultModelPlaceholder')}
              options={modelOptions}
            />
          </Form.Item>
          {providerModal?.provider ? (
            <Space wrap>
              {providerModal.provider.pluginProviderId ? (
                <Button
                  size="small"
                  icon={<SyncOutlined />}
                  onClick={() => void handleSyncPluginModels(providerModal.provider as AgentProvider)}
                >
                  {t('agentCli.syncModels')}
                </Button>
              ) : null}
              {agent?.ui.supportsModelFetch ? (
                <Button
                  size="small"
                  onClick={() => void handleFetchModels(providerModal.provider as AgentProvider)}
                >
                  {t('agentCli.fetchModels')}
                </Button>
              ) : null}
              <Button
                size="small"
                onClick={() => void handleTestConnectivity(providerModal.provider as AgentProvider)}
              >
                {t('agentCli.testConnectivity')}
              </Button>
            </Space>
          ) : null}
        </Form>
      </Modal>
    </div>
  );
};

function stateLabel(
  state: AgentTakeoverStatus['state'],
  t: (key: string) => string,
): string {
  switch (state) {
    case 'takeover_applied':
      return t('agentCli.state.takeoverApplied');
    case 'gateway_stopped':
      return t('agentCli.state.gatewayStopped');
    case 'outdated_origin':
      return t('agentCli.state.outdatedOrigin');
    case 'drifted':
      return t('agentCli.state.drifted');
    case 'restore_unavailable':
      return t('agentCli.state.restoreUnavailable');
    default:
      return t('agentCli.state.notTakenOver');
  }
}

export default PluginCliPage;
