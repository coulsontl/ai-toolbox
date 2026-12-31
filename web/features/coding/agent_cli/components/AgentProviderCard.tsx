import React from 'react';
import { Button, Space, Tooltip, Typography } from '@/ui';
import {
  ApiOutlined,
  CheckOutlined,
  CopyOutlined,
  DeleteOutlined,
  EditOutlined,
  PlusOutlined,
  SyncOutlined,
  ThunderboltOutlined,
} from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import { useNavigate } from 'react-router-dom';
import { BarChart2 } from 'lucide-react';
import AppliedTag from '@/components/common/AppliedTag';
import ProxyTag from '@/components/common/ProxyTag';
import ProviderNameLink from '@/components/common/ProviderNameLink';
import { isPluginRoutedProvider, useRootCompatEnabled } from '@/features/coding/shared/gateway';
import { normalizeGatewayApiFormat } from '@/features/coding/shared/gateway/providerProtocol';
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
import { resolveAgentCardStyle } from '../utils/agentCardStyle';
import {
  agentProviderNeedsGatewayProxy,
  hasNonV1VersionPathSegment,
  isGatewayRequiredProfile,
  isRawFullUrlProvider,
} from '../utils/agentGatewayProxyNeed';

const { Text } = Typography;

export interface AgentProviderCardHandlers {
  onEdit: (provider: AgentProvider) => void;
  onCopy: (provider: AgentProvider) => void;
  onDelete: (provider: AgentProvider) => void;
  /** Apply the provider's own endpoint (protocol matches the CLI). */
  onApplyDirect: (provider: AgentProvider) => void;
  /** Apply the provider through the local gateway (protocol/plugin needs it). */
  onApplyWithProxy: (provider: AgentProvider) => void;
  /** Move an applied-direct provider onto the gateway. */
  onEngageProxy: (provider: AgentProvider) => void;
  /** Switch the gateway's primary provider to this row. */
  onSwitchProxy: (provider: AgentProvider) => void;
  /** Leave the gateway and apply this provider's endpoint directly. */
  onRestoreDirectProvider: (provider: AgentProvider) => void;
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
  /** The protocol the manifest declares (compared with `provider.apiFormat`). */
  gatewayProtocol: string;
  /** The current takeover wrote a direct endpoint instead of the gateway URL. */
  statusDirect: boolean;
  /** Whether the local proxy gateway is running; gates the proxy buttons. */
  gatewayRunning: boolean;
  /** Localized CLI name, interpolated into the protocol-mismatch hint. */
  localizedToolName: string;
  takeoverActive: boolean;
  canDragProviders: boolean;
  batch: ProviderBatchSelection<string>;
  /** Test / plugin-sync work on this card; it never spins the apply button. */
  busy: boolean;
  /** Another card's apply/unapply is rewriting the config file. */
  takeoverBusy: boolean;
  /** This card's apply is in flight. */
  applying: boolean;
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
 * "applied"; one model is made default), so no apply/proxy buttons are passed
 * and its cells use the per-provider enable switch in the action slot. A CLI
 * that declares `ui.cardStyle: "opencode"` together with `gateway_only` /
 * `single_active` is rendered with the Codex style fallback (see
 * `resolveAgentCardStyle`), because that style owns the header apply action.
 *
 * For the two apply modes the card mirrors `CodexProviderCard`'s state machine
 * (see `utils/agentGatewayProxyNeed.ts` for the "must use the gateway?"
 * predicate): applied-direct → 网关代理; applied-proxied → 恢复直连 (locked when
 * the provider cannot run without the gateway); unapplied → 应用 (direct when
 * the protocol matches) or 应用并代理; another row while proxied → 切换代理.
 */
const AgentProviderCard: React.FC<AgentProviderCardProps> = ({
  provider,
  cardStyle,
  viewMode,
  supportsModelFetch,
  modelManagement,
  providerMode,
  gatewayProtocol,
  statusDirect,
  gatewayRunning,
  localizedToolName,
  takeoverActive,
  canDragProviders,
  batch,
  busy,
  takeoverBusy,
  applying,
  modelSelectionMode,
  selectedModelIds,
  handlers,
}) => {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const rootCompatEnabled = useRootCompatEnabled();

  // `multi_catalog` writes every provider into one catalog and has no
  // per-provider apply action.
  const isMultiCatalog = providerMode === 'multi_catalog';
  // `OpenCodeStyleCard` has no header apply/gateway actions by design, so an
  // `opencode` declaration outside `multi_catalog` falls back to the Codex
  // style, whose shape (catalog + one active provider) matches those modes.
  const effectiveCardStyle = resolveAgentCardStyle(cardStyle, providerMode);
  /**
   * The exact question the Codex card asks: a `gateway_only` agent, a
   * plugin-backed row, or a protocol that differs from `gateway.protocol` can
   * never be written as a direct endpoint.
   */
  const needsGatewayProxy = React.useMemo(
    () => agentProviderNeedsGatewayProxy(
      provider,
      providerMode,
      gatewayProtocol,
      rootCompatEnabled,
    ),
    [gatewayProtocol, provider, providerMode, rootCompatEnabled],
  );
  /**
   * `direct` on the takeover status tells whether the current takeover wrote
   * the provider's own endpoint. A takeover without that flag is a gateway
   * takeover, so the card shows the proxy state (the same meaning as the native
   * CLIs' `gatewayProxyActive`).
   */
  const gatewayProxyActive = takeoverActive && !statusDirect;
  const showRuntimeApplied = provider.isApplied && takeoverActive;
  const showProxyTag = showRuntimeApplied && gatewayProxyActive;
  // Every apply/proxy action rewrites the same config file. While one is in
  // flight, the other actions on every card stay disabled; only the running
  // one spins (`applying` / `unapplyBusy` own their own loading).
  const actionsBlocked = takeoverBusy && !applying;

  // Applied direct (`single_active`): the only remaining runtime move is onto
  // the gateway. `gateway_only` never reaches this branch (its takeovers are
  // always proxied).
  const showGatewayProxyAction =
    !isMultiCatalog &&
    showRuntimeApplied &&
    !gatewayProxyActive &&
    providerMode === 'single_active' &&
    !provider.isDisabled;
  // Applied proxied: restore direct only when the provider can actually run
  // without the gateway. `gateway_only` and plugin-routed rows keep the
  // takeover and explain why on hover.
  const canShowRestoreDirect =
    !isMultiCatalog && showRuntimeApplied && gatewayProxyActive && !needsGatewayProxy;
  const canShowRestoreDirectUnavailable =
    !isMultiCatalog && showRuntimeApplied && gatewayProxyActive && needsGatewayProxy;
  // Another third-party row while the gateway owns the runtime: switch the
  // gateway's primary provider to it. A disabled row stays visible but locked,
  // so the card says why it cannot take over.
  const canSwitchProxy =
    !isMultiCatalog &&
    gatewayProxyActive &&
    !showRuntimeApplied &&
    !provider.isDisabled;
  const showLockedApply =
    !isMultiCatalog &&
    gatewayProxyActive &&
    !showRuntimeApplied &&
    provider.isDisabled;
  const showApplyWithProxyAction =
    !isMultiCatalog &&
    !gatewayProxyActive &&
    !showRuntimeApplied &&
    needsGatewayProxy;
  const showDirectApplyAction =
    !isMultiCatalog &&
    !gatewayProxyActive &&
    !showRuntimeApplied &&
    !needsGatewayProxy;

  // Channels the direct projection cannot serve even with a matching format
  // (Copilot, raw full URLs, non-`/v1` version paths on chat agents).
  const channelRequiresGatewayAdaptation =
    isGatewayRequiredProfile(provider.meta)
    || isRawFullUrlProvider(provider.baseUrl, provider.meta)
    || (
      normalizeGatewayApiFormat(gatewayProtocol) === 'openai_chat'
      && hasNonV1VersionPathSegment(provider.baseUrl)
    );

  /**
   * The restore-direct hint splits by the reason the provider cannot run
   * direct. The protocol sentence names the CLI; the gateway-only, plugin and
   * channel-adaptation sentences name the structural block instead.
   */
  const restoreDirectUnavailableTitle = providerMode === 'gateway_only'
    ? t('gateway.proxy.restoreDirectUnavailableHintGatewayOnly')
    : (Boolean(provider.pluginProviderId)
        || isPluginRoutedProvider({
          meta: provider.meta,
          baseUrl: provider.baseUrl,
          rootCompatEnabled,
        }))
      ? t('gateway.proxy.restoreDirectUnavailableHintPlugin')
      : channelRequiresGatewayAdaptation
        ? t('gateway.proxy.restoreDirectUnavailableHintChannel')
        : t('gateway.proxy.restoreDirectUnavailableHintProtocol', { cli: localizedToolName });

  const applyWithProxyDisabled = provider.isDisabled || !gatewayRunning || actionsBlocked;
  const applyWithProxyTooltip = provider.isDisabled
    ? t('agentCli.disabled')
    : !gatewayRunning
      ? t('gateway.proxy.needGatewayRunningTooltip')
      : t('gateway.proxy.applyWithProxyHint');

  // The only action that lives in `primaryAction` is the direct apply — the
  // same split the Codex card makes (proxy variants live in `gatewayActions`).
  const primaryAction: ProviderCardActions['primaryAction'] | undefined =
    showDirectApplyAction
      ? {
          label: t('agentCli.apply'),
          icon: <CheckOutlined />,
          onClick: () => handlers.onApplyDirect(provider),
          loading: applying,
          disabled: provider.isDisabled || actionsBlocked,
          disabledReason: provider.isDisabled ? t('agentCli.disabled') : undefined,
        }
      : undefined;

  /**
   * The apply / proxy matrix, identical to `CodexProviderCard`:
   *
   * 1. applied direct → 网关代理;
   * 2. applied proxied → 恢复直连 (clickable when the protocol matches,
   *    locked otherwise);
   * 3. not applied, not proxied → 应用 (direct) or 应用并代理;
   * 4. gateway owns the runtime, another row → 切换代理 (or a locked 应用 when
   *    that row is disabled).
   */
  const gatewayActions = (
    <>
      {showGatewayProxyAction && (
        <Tooltip
          title={
            gatewayRunning
              ? t('gateway.proxy.singleHint')
              : t('gateway.proxy.needGatewayRunningTooltip')
          }
        >
          <span>
            <Button
              type="link"
              size="small"
              icon={<ApiOutlined />}
              onClick={() => handlers.onEngageProxy(provider)}
              disabled={!gatewayRunning || actionsBlocked}
              loading={applying}
            >
              {t('gateway.proxy.singleButton')}
            </Button>
          </span>
        </Tooltip>
      )}
      {canShowRestoreDirect && (
        <Tooltip title={t('gateway.proxy.restoreDirectHint')}>
          <Button
            type="link"
            size="small"
            onClick={() => handlers.onRestoreDirectProvider(provider)}
            disabled={actionsBlocked}
            loading={applying}
          >
            {t('gateway.proxy.restoreDirectButton')}
          </Button>
        </Tooltip>
      )}
      {canShowRestoreDirectUnavailable && (
        <Tooltip title={restoreDirectUnavailableTitle}>
          <Button type="link" size="small" disabled>
            {t('gateway.proxy.restoreDirectButton')}
          </Button>
        </Tooltip>
      )}
      {showApplyWithProxyAction && (
        <Tooltip title={applyWithProxyTooltip}>
          <span>
            <Button
              type="link"
              size="small"
              icon={<CheckOutlined />}
              onClick={() => handlers.onApplyWithProxy(provider)}
              disabled={applyWithProxyDisabled}
              loading={applying}
            >
              {t('gateway.proxy.applyWithProxyButton')}
            </Button>
          </span>
        </Tooltip>
      )}
      {canSwitchProxy && (
        <Tooltip
          title={
            gatewayRunning
              ? t('gateway.proxy.switchPrimaryHint')
              : t('gateway.proxy.needGatewayRunningTooltip')
          }
        >
          <span>
            <Button
              type="link"
              size="small"
              icon={<CheckOutlined />}
              onClick={() => handlers.onSwitchProxy(provider)}
              disabled={!gatewayRunning || actionsBlocked}
              loading={applying}
            >
              {t('gateway.proxy.switchPrimaryButton')}
            </Button>
          </span>
        </Tooltip>
      )}
      {showLockedApply && (
        <Tooltip title={t('agentCli.disabled')}>
          <span>
            <Button type="link" size="small" icon={<CheckOutlined />} disabled>
              {t('agentCli.apply')}
            </Button>
          </span>
        </Tooltip>
      )}
    </>
  );

  const providerState: ProviderCardState = {
    isDisabled: provider.isDisabled,
    onToggleDisabled: (enabled) => handlers.onToggleDisabled(provider, enabled),
    pluginBadge: provider.pluginProviderId
      ? { label: t('plugins.kind.provider'), providerId: provider.pluginProviderId }
      : undefined,
    dimmed: provider.isDisabled,
    accent: showRuntimeApplied ? 'applied' : undefined,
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
    gatewayActions,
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

  /**
   * The state tags of a provider, shared by both layouts: the same
   * `AppliedTag` / `ProxyTag` / statistics pair the Codex card uses. The
   * disabled state is carried by `dimmed` and the switch itself, so the tag row
   * does not repeat it.
   */
  const statusTags = (
    <>
      {showRuntimeApplied ? <AppliedTag>{t('agentCli.applied')}</AppliedTag> : null}
      {showProxyTag ? <ProxyTag>{t('gateway.proxy.proxyTag')}</ProxyTag> : null}
      {showProxyTag ? (
        <Tooltip title={t('gateway.proxy.statisticsTooltip')}>
          <BarChart2
            size={14}
            aria-label={t('gateway.proxy.statisticsTooltip')}
            onClick={(event) => {
              event.stopPropagation();
              navigate('/gateway/statistics');
            }}
            style={{
              color: 'var(--color-text-tertiary)',
              cursor: 'pointer',
              flexShrink: 0,
            }}
          />
        </Tooltip>
      ) : null}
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
        // Plugin cells state only the default model and carry no `launchAction`;
        // the action row stays on that line so every cell in the grid shares the
        // same 68px compact shape as `AgentOfficialAccountCard` and the Codex /
        // Kimi / Gemini CLI / Grok grids. In `multi_catalog` the slot also holds
        // the one per-provider control there is (no provider-level apply).
        actionPlacement="subtitle"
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
          // The panel renders the same computed actions the grid cell does, so
          // "the sidebar offers what the card offers" is a fact about the code.
          primaryActions: (
            <>
              {gatewayActions}
              {renderProviderPrimaryAction(primaryAction)}
            </>
          ),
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
  if (effectiveCardStyle === 'claude') {
    return <ClaudeStyleCard {...sharedProps} />;
  }
  if (effectiveCardStyle === 'opencode') {
    return <OpenCodeStyleCard {...sharedProps} />;
  }
  return <CodexStyleCard {...sharedProps} />;
};

export default AgentProviderCard;
