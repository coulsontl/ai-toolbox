import React from 'react';
import { Button, Space, Tag, Typography } from 'antd';
import {
  ApiOutlined,
  CopyOutlined,
  DeleteOutlined,
  EditOutlined,
  PlusOutlined,
  SyncOutlined,
  ThunderboltOutlined,
} from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import ProviderNameLink from '@/components/common/ProviderNameLink';
import type { ProviderBatchSelection } from '@/features/coding/shared/providerList';
import type { ProviderViewMode } from '@/features/coding/shared/providerList/useProviderListViewPrefs';
import {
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
import {
  ProviderEnabledSwitch,
  renderProviderPrimaryAction,
} from '@/features/coding/shared/providerCardVariants/providerCardActions';
import ProviderModelSection from '@/features/coding/shared/providerCardVariants/ProviderModelSection';
import type {
  AgentCardStyle,
  AgentProvider,
  AgentProviderMode,
} from '@/services/pluginAgentsApi';

const { Text } = Typography;

export interface AgentProviderCardHandlers {
  onEdit: (provider: AgentProvider) => void;
  onCopy: (provider: AgentProvider) => void;
  onDelete: (provider: AgentProvider) => void;
  onApply: (provider: AgentProvider) => void;
  onUnapply: () => void;
  onToggleDisabled: (provider: AgentProvider, enabled: boolean) => void;
  onSyncPluginModels: (provider: AgentProvider) => void;
  onTestConnectivity: (provider: AgentProvider) => void;
  onFetchModels: (provider: AgentProvider) => void;
  onTestModels: (provider: AgentProvider) => void;
  onAddModel: (provider: AgentProvider) => void;
  onEditModel: (provider: AgentProvider, modelId: string) => void;
  onCopyModel: (provider: AgentProvider, modelId: string) => void;
  onDeleteModel: (provider: AgentProvider, modelId: string) => void;
  onDeleteLegacyModel: (provider: AgentProvider, modelId: string) => void;
  onSetPrimaryModel: (provider: AgentProvider, modelId: string) => void;
  onReorderModels: (provider: AgentProvider, orderedModelIds: string[]) => void;
  onToggleModelSelection: (provider: AgentProvider, modelId: string, selected: boolean) => void;
  onToggleBatchDeleteMode: (provider: AgentProvider) => void;
  onBatchDeleteModels: (provider: AgentProvider) => void;
}

export interface AgentProviderCardProps {
  provider: AgentProvider;
  cardStyle: AgentCardStyle;
  viewMode: ProviderViewMode;
  supportsModelFetch: boolean;
  modelManagement: boolean;
  /** `gateway_only` applies through the gateway; direct modes write the endpoint. */
  providerMode: AgentProviderMode;
  takeoverActive: boolean;
  canRestoreDirect: boolean;
  canDragProviders: boolean;
  batch: ProviderBatchSelection<string>;
  /** Test / plugin-sync work on this card; it never spins the apply button. */
  busy: boolean;
  /** Another card's apply/unapply is rewriting the config file. */
  takeoverBusy: boolean;
  /** This card's apply is in flight. */
  applying: boolean;
  unapplyBusy: boolean;
  modelSelectionMode: boolean;
  selectedModelIds: string[];
  handlers: AgentProviderCardHandlers;
}

/**
 * Thin mapping layer between an agent provider row and the shared card
 * variants. Both layouts receive the same `providerState` / `actions` /
 * `modelSection` objects, so their controls cannot drift.
 *
 * The interaction model comes from `providers.mode`, not from the visual card
 * style: `multi_catalog` has no per-provider apply (a provider is never
 * "applied"; one model is made default), so no primary action is passed and
 * its cells use the per-provider enable switch in the action slot. A CLI that
 * happens to use the `opencode` card style but declares `gateway_only` /
 * `single_active` still gets the apply action.
 */
const AgentProviderCard: React.FC<AgentProviderCardProps> = ({
  provider,
  cardStyle,
  viewMode,
  supportsModelFetch,
  modelManagement,
  providerMode,
  takeoverActive,
  canRestoreDirect,
  canDragProviders,
  batch,
  busy,
  takeoverBusy,
  applying,
  unapplyBusy,
  modelSelectionMode,
  selectedModelIds,
  handlers,
}) => {
  const { t } = useTranslation();

  const showsUnapply = takeoverActive && provider.isApplied;
  // A plugin agent never talks to the upstream provider directly: applying
  // writes the gateway URL into the agent's own config, and unapplying
  // restores the agent's official configuration (Antigravity goes back to
  // Google login). This is NOT the native CLIs' "restore direct", so protocol
  // comparison must not gate it; only a missing backup makes unapply
  // impossible.
  const unapplyUnavailable = provider.isApplied && takeoverActive && !canRestoreDirect;
  const primaryBlockedReason = provider.isDisabled
    ? t('agentCli.disabled')
    : showsUnapply && unapplyUnavailable
      ? t('agentCli.state.restoreUnavailable')
      : undefined;
  const primaryBlocked = provider.isDisabled || (showsUnapply && unapplyUnavailable);

  // `multi_catalog` writes every provider into one catalog and has no
  // per-provider apply action; `single_active` applies one provider directly
  // and unapplying restores the official configuration.
  const isMultiCatalog = providerMode === 'multi_catalog';
  // Only the card whose action is running spins; every other apply/unapply is
  // disabled while the config file is being rewritten.
  const primaryLoading = showsUnapply ? unapplyBusy : applying;
  const primaryTakeoverBlocked = takeoverBusy && !primaryLoading;
  const primaryAction: ProviderCardActions['primaryAction'] | undefined =
    isMultiCatalog
      ? undefined
      : {
      label: showsUnapply ? t('agentCli.unapply') : t('agentCli.apply'),
      onClick: () => (showsUnapply ? handlers.onUnapply() : handlers.onApply(provider)),
      loading: primaryLoading,
      disabled: primaryBlocked || primaryTakeoverBlocked,
      disabledReason: primaryBlockedReason,
      // `locked` keeps the greyed action visible with its reason; the shared
      // renderer reads `tooltip` on that branch.
      locked: primaryBlocked,
      tooltip: primaryBlocked ? primaryBlockedReason : undefined,
    };

  const providerState: ProviderCardState = {
    isDisabled: provider.isDisabled,
    onToggleDisabled: (enabled) => handlers.onToggleDisabled(provider, enabled),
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
  };

  const actions: ProviderCardActions = {
    onEdit: () => handlers.onEdit(provider),
    onCopy: () => handlers.onCopy(provider),
    onDelete: () => handlers.onDelete(provider),
    deleteDisabledReason: provider.isApplied ? t('agentCli.deleteApplied') : undefined,
    onSyncPluginModels: provider.pluginProviderId
      ? () => handlers.onSyncPluginModels(provider)
      : undefined,
    onFetchModels: supportsModelFetch
      ? () => handlers.onFetchModels(provider)
      : undefined,
    // The grid has no model section; without this the full-management model
    // list would become unreachable after switching to the compact layout.
    onAddModel: modelManagement ? () => handlers.onAddModel(provider) : undefined,
    onTestConnectivity: () => handlers.onTestConnectivity(provider),
    primaryAction,
  };

  const buildModelSection = (): ProviderCardModels => {
    const shared: ProviderCardModels = {
      models: provider.models.map((model) => ({
        id: model.id,
        name: model.name,
        contextLimit: model.maxContextTokens ?? undefined,
        outputLimit: model.maxOutputTokens ?? undefined,
        isPrimary: model.id === provider.defaultModel,
      })),
      onSetPrimaryModel: (modelId) => handlers.onSetPrimaryModel(provider, modelId),
      onFetchModels: supportsModelFetch
        ? () => handlers.onFetchModels(provider)
        : undefined,
      fetchDisabled: provider.isDisabled,
      fetchDisabledTooltip: provider.isDisabled ? t('agentCli.disabled') : undefined,
      // The SOP's probe entry is the model toolbar, and it opens the shared
      // per-model connectivity dialog.
      onTestModels: () => handlers.onTestModels(provider),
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
        onAddModel: () => handlers.onEdit(provider),
        onEditModel: () => handlers.onEdit(provider),
        onDeleteModel: (modelId) => handlers.onDeleteLegacyModel(provider, modelId),
      };
    }

    return {
      ...shared,
      onAddModel: () => handlers.onAddModel(provider),
      onEditModel: (modelId) => handlers.onEditModel(provider, modelId),
      onCopyModel: (modelId) => handlers.onCopyModel(provider, modelId),
      onDeleteModel: (modelId) => handlers.onDeleteModel(provider, modelId),
      onReorderModels: (orderedModelIds) => handlers.onReorderModels(provider, orderedModelIds),
      modelsDraggable: true,
      modelSelectionMode,
      selectedModelIds,
      onToggleModelSelection: (modelId, selected) =>
        handlers.onToggleModelSelection(provider, modelId, selected),
      onToggleBatchDeleteMode: () => handlers.onToggleBatchDeleteMode(provider),
      onBatchDeleteModels: () => handlers.onBatchDeleteModels(provider),
    };
  };

  const modelSection = buildModelSection();

  /** The state tags of a provider, shared by both layouts. */
  const statusTags = (
    <>
      {provider.isApplied ? <Tag color="blue">{t('agentCli.applied')}</Tag> : null}
      {provider.isDisabled ? <Tag>{t('agentCli.disabled')}</Tag> : null}
    </>
  );

  const buildDetailSections = (): ProviderDetailSection[] => {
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

  const cardModel: ProviderCardModel = {
    id: provider.id,
    name: provider.name,
    baseUrl: provider.baseUrl,
  };

  /**
   * The second line of the list card. The three styles read `metaEntries`
   * (not `ProviderCardModel.meta`), in the order endpoint → protocol → default
   * model → note.
   */
  const metaEntries: ProviderCardMetaEntry[] = [
    { kind: 'code', value: provider.baseUrl },
    { kind: 'tag', value: t(`agentCli.apiFormatOptions.${provider.apiFormat}`), color: 'blue' },
    {
      kind: 'code',
      label: t('agentCli.defaultModel'),
      value: provider.defaultModel || t('common.notSet'),
    },
  ];
  if (provider.notes) {
    metaEntries.push({ kind: 'text', value: provider.notes });
  }

  if (viewMode === 'card') {
    return (
      <ProviderCompactCard
        provider={cardModel}
        providerState={providerState}
        actions={actions}
        nameTags={statusTags}
        subtitle={[{ label: t('agentCli.defaultModel'), value: provider.defaultModel || '—' }]}
        // No provider-level apply exists in `multi_catalog`, so the row's
        // action slot holds the one per-provider control there is.
        actionPlacement={isMultiCatalog ? 'subtitle' : 'footer'}
        cellControl={isMultiCatalog ? (
          <ProviderEnabledSwitch
            isDisabled={provider.isDisabled}
            onToggleDisabled={(enabled) => handlers.onToggleDisabled(provider, enabled)}
          />
        ) : undefined}
        extraMenuItems={[
          ...(modelManagement
            ? [{
                key: 'addModel',
                label: t('common.model.addModel'),
                icon: <PlusOutlined />,
                disabled: provider.isDisabled,
              }]
            : []),
          ...(supportsModelFetch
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
          statusTags,
          sections: buildDetailSections(),
          primaryActions: renderProviderPrimaryAction(primaryAction),
          secondaryActions: (
            <Space size={4} wrap>
              <Button
                size="small"
                type="text"
                icon={<ApiOutlined />}
                onClick={() => handlers.onTestConnectivity(provider)}
                disabled={provider.isDisabled || busy}
                title={provider.isDisabled ? t('agentCli.disabled') : undefined}
              >
                {t('agentCli.testConnectivity')}
              </Button>
              <Button
                size="small"
                type="text"
                icon={<EditOutlined />}
                onClick={() => handlers.onEdit(provider)}
              >
                {t('common.edit')}
              </Button>
              <Button
                size="small"
                type="text"
                icon={<CopyOutlined />}
                onClick={() => handlers.onCopy(provider)}
              >
                {t('common.copy')}
              </Button>
              <Button
                size="small"
                type="text"
                danger
                icon={<DeleteOutlined />}
                onClick={() => handlers.onDelete(provider)}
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
  }

  const sharedProps = {
    provider: cardModel,
    providerState,
    actions,
    modelSection,
    nameTags: statusTags,
    metaEntries,
  };
  if (cardStyle === 'claude') {
    return <ClaudeStyleCard {...sharedProps} />;
  }
  if (cardStyle === 'opencode') {
    return <OpenCodeStyleCard {...sharedProps} />;
  }
  return <CodexStyleCard {...sharedProps} />;
};

export default AgentProviderCard;
