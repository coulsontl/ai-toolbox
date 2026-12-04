import React from 'react';
import { Button, Space, Tag, Tooltip } from 'antd';
import { CopyOutlined, DeleteOutlined, EditOutlined, ShareAltOutlined } from '@ant-design/icons';
import { useTranslation } from 'react-i18next';
import ProviderNameLink from '@/components/common/ProviderNameLink';
import OpenCodeStyleCard from '@/features/coding/shared/providerCardVariants/OpenCodeStyleCard';
import { usePluginProviderCardMeta } from '@/features/coding/shared/plugins/pluginCardMeta';
import ProviderModelSection from '@/features/coding/shared/providerCardVariants/ProviderModelSection';
import type {
  ProviderCardModels,
  ProviderCardVariantProps,
} from '@/features/coding/shared/providerCardVariants/types';
import {
  ProviderCompactCard,
  type ProviderDetailSection,
} from '@/features/coding/shared/providerCardView';
import type { ProviderViewMode } from '@/features/coding/shared/providerList';
import type {
  ModelDisplayData,
  ProviderConnectivityStatusItem,
} from '@/components/common/ProviderCard/types';
import type { DshRuntimeProviderView } from '@/types/dsh';
import { dshApiToSdkName } from '../utils/dshFetchedModels';
import { getDshModelRecords, getStringField } from '../utils/providerModels';
import {
  getDshEffectiveApi,
  getDshEffectiveBaseUrl,
  isCatalogOwnedRoute,
} from '../utils/providerConfig';

/** The backend only reports whether a credential ref exists, not its value. */
const MASKED_CREDENTIAL = '••••••••';

interface DshProviderCardProps {
  provider: DshRuntimeProviderView;
  /** The model `agent-default-model` starts sessions with, when this route owns it. */
  defaultModelId?: string;
  /** `'card'` renders the compact grid cell plus the detail sidebar. */
  viewMode?: ProviderViewMode;
  selectable?: boolean;
  selected?: boolean;
  onSelectChange?: (selected: boolean) => void;
  /** Why this row cannot be picked in selection mode (disabled checkbox tooltip). */
  selectDisabledReason?: string;
  connectivityStatus?: ProviderConnectivityStatusItem;
  /** Set while search or a non-`custom` sort makes the visible order not the stored one. */
  dragDisabled?: boolean;

  onEdit?: () => void;
  onCopy?: () => void;
  onShare?: () => void;
  onDelete?: () => void;
  deleteDisabledReason?: string;

  /** Model catalog actions. Omit a handler to hide its button. */
  onAddModel?: () => void;
  onEditModel?: (modelId: string) => void;
  onCopyModel?: (modelId: string) => void;
  onDeleteModel?: (modelId: string) => void;
  onSetPrimaryModel?: (modelId: string) => void;
  onReorderModels?: (modelIds: string[]) => void;
  modelSelectionMode?: boolean;
  selectedModelIds?: string[];
  onToggleModelSelection?: (modelId: string, selected: boolean) => void;
  onToggleBatchDeleteMode?: () => void;
  onBatchDeleteModels?: () => void;

  /** Whole-catalog probes: connectivity and upstream model discovery. */
  onTestModels?: () => void;
  testModelsDisabled?: boolean;
  testModelsDisabledTooltip?: string;
  onFetchModels?: () => void;
  fetchDisabled?: boolean;
  fetchDisabledTooltip?: string;
}

/**
 * A dsh route, rendered in the OpenCode style.
 *
 * dsh keeps a per-route catalog under `llm-pi-ai.providers` and has no
 * provider-level "apply": `agent-default-model` names one model inside one
 * route, and `设为默认` on a model row moves that pointer. That is the OpenCode
 * shape.
 *
 * A built-in / catalog-backed route (`isBuiltin`, or `modelSource === 'builtin'`)
 * takes its display name and protocol from the adapter, but that says nothing
 * about who owns its configuration. A route with a user-layer
 * `llm-pi-ai.providers.<route>` entry (or a stored credential) is removable and
 * draggable like any other; only a route with no user-layer record at all gets
 * no delete action and no grip, because there is nothing to delete or reorder.
 * The default pointer still blocks deletion; the page passes that reason.
 */
const DshProviderCard: React.FC<DshProviderCardProps> = ({
  provider,
  defaultModelId,
  viewMode = 'list',
  selectable = false,
  selected = false,
  onSelectChange,
  selectDisabledReason,
  connectivityStatus,
  dragDisabled = false,
  onEdit,
  onCopy,
  onShare,
  onDelete,
  deleteDisabledReason,
  onAddModel,
  onEditModel,
  onCopyModel,
  onDeleteModel,
  onSetPrimaryModel,
  onReorderModels,
  modelSelectionMode = false,
  selectedModelIds = [],
  onToggleModelSelection,
  onToggleBatchDeleteMode,
  onBatchDeleteModels,
  onTestModels,
  testModelsDisabled = false,
  testModelsDisabledTooltip,
  onFetchModels,
  fetchDisabled = false,
  fetchDisabledTooltip,
}) => {
  const { t } = useTranslation();
  // A catalog route has neither `baseURL` nor `api` in its own entry; the
  // adapter supplies both, so the card must show the effective values.
  const baseUrl = getDshEffectiveBaseUrl(provider);
  const pluginCardMeta = usePluginProviderCardMeta({
    baseUrl,
    providerId: provider.providerKey,
  });
  const api = getDshEffectiveApi(provider);
  // The card shows the effective protocol even when only the adapter catalog
  // declares it; the apiKeyEnv tag states where the credential lives. The
  // predicate is shared with the editor modal and the page's save path — a card
  // that keeps its own copy is how "copy this route" once produced a route with
  // no name or protocol.
  const isBuiltInChannel = isCatalogOwnedRoute(provider, false);
  // Ownership is decided by the user layer, not by the catalog: `provider.provider`
  // is the `llm-pi-ai.providers.<route>` entry, which is also what gives a route
  // a stored position to drag. A bundled catalog route has no such row until the
  // user pins one, so it cannot be reordered.
  const hasProviderEntry = provider.provider !== undefined;
  const canReorderModels = !modelSelectionMode
    && hasProviderEntry
    && provider.modelSource !== 'builtin';

  const modelRows = React.useMemo<ModelDisplayData[]>(
    () => getDshModelRecords(provider).map((entry) => ({
      id: entry.id,
      name: getStringField(entry.model, 'name') || entry.id,
      contextLimit: typeof entry.model.contextWindow === 'number' ? entry.model.contextWindow : undefined,
      outputLimit: typeof entry.model.maxTokens === 'number' ? entry.model.maxTokens : undefined,
      // dsh stores the pointer in `agent-default-model`, not on the route.
      isPrimary: Boolean(defaultModelId) && defaultModelId === entry.id,
    })),
    [provider, defaultModelId],
  );

  const modelSection: ProviderCardModels = {
    models: modelRows,
    // A catalog whose `models` list was inherited from the adapter has no rows
    // in the file to rewrite, so dragging it would materialize the whole catalog.
    // A route that pinned its own list (even a catalog route) has a real order.
    modelsDraggable: canReorderModels,
    onReorderModels: canReorderModels ? onReorderModels : undefined,
    onSetPrimaryModel,
    modelSelectionMode,
    selectedModelIds,
    onToggleModelSelection,
    onToggleBatchDeleteMode,
    onBatchDeleteModels,
    onTestModels,
    testModelsDisabled,
    testModelsDisabledTooltip,
    onFetchModels,
    fetchDisabled,
    fetchDisabledTooltip,
    onAddModel,
    onEditModel,
    onCopyModel,
    onDeleteModel,
  };

  const nameTags = (
    <>
      {provider.modelSource === 'builtin' && (
        <Tag style={{ margin: 0 }}>
          {t('dsh.model.modelSourceBuiltin', { defaultValue: '内置 · 适配器默认模型' })}
        </Tag>
      )}
      {/* The ref name is a fact for every route, including a catalog-backed
          one: it is how a user checks which credential an override shares
          before deleting either of them. */}
      {provider.apiKeyEnv && (
        <Tag style={{ margin: 0 }}>{provider.apiKeyEnv}</Tag>
      )}
    </>
  );

  const props: ProviderCardVariantProps = {
    provider: {
      id: provider.providerKey,
      name: provider.displayName,
      // `dshApiToSdkName` maps anything unknown to `@ai-sdk/openai-compatible`,
      // so calling it on an empty `api` would state a protocol the route never
      // declared. A route with no `api` says where its credential lives
      // instead — the fact a user actually needs before wiring a gateway.
      sdkName: api ? dshApiToSdkName(api) : (provider.apiKeyEnv || t('dsh.provider.builtinHint', { defaultValue: '内置供应商' })),
      baseUrl,
    },
    providerState: {
      draggable: hasProviderEntry && !selectable && !dragDisabled,
      sortableId: provider.providerKey,
      connectivityStatus,
      pluginBadge: pluginCardMeta.pluginBadge,
      selectable,
      selected,
      onSelectChange,
      selectDisabledReason,
    },
    actions: {
      // A catalog-backed route is still editable: that is how a user pins an
      // explicit `models` list on top of the bundled catalog. The page decides
      // whether it also has user-layer data to delete; this layer only forwards
      // the handler and the default-pointer reason.
      onEdit,
      onCopy,
      onShare,
      ...pluginCardMeta.pluginActions,
      onDelete,
      deleteConfirm: false,
      deleteDisabledReason,
    },
    nameTags,
    modelSection,
  };

  if (viewMode !== 'card') {
    return <OpenCodeStyleCard {...props} />;
  }

  const defaultModelName = defaultModelId
    ? modelRows.find((row) => row.id === defaultModelId)?.name ?? defaultModelId
    : undefined;

  // The grid cell only carries "more"; the sidebar carries the rest so it can
  // do everything the list row can. The page passes handlers for every action
  // that is available for the route; a missing handler skips its button rather
  // than drawing a dead control (a catalog route with no user-layer record has
  // no delete action).
  const secondaryActions = (
    <Space size={4} wrap>
      {onEdit && (
        <Button size="small" type="text" icon={<EditOutlined />} onClick={onEdit}>
          {t('common.edit')}
        </Button>
      )}
      {onCopy && (
        <Button size="small" type="text" icon={<CopyOutlined />} onClick={onCopy}>
          {t('common.copy')}
        </Button>
      )}
      {onShare && (
        <Button size="small" type="text" icon={<ShareAltOutlined />} onClick={onShare}>
          {t('common.share')}
        </Button>
      )}
      {onDelete && (
        <Tooltip title={deleteDisabledReason}>
          <span>
            <Button
              size="small"
              type="text"
              danger
              icon={<DeleteOutlined />}
              disabled={Boolean(deleteDisabledReason)}
              onClick={() => {
                if (!deleteDisabledReason) {
                  onDelete();
                }
              }}
            >
              {t('common.delete')}
            </Button>
          </span>
        </Tooltip>
      )}
    </Space>
  );

  const detailSections: ProviderDetailSection[] = [{
    key: 'connection',
    title: t('common.provider.connectionTitle'),
    fields: [
      {
        key: 'baseUrl',
        label: t('dsh.provider.baseUrl', { defaultValue: 'Base URL' }),
        value: baseUrl,
        emptyText: t('common.provider.notConfigured'),
        copyable: true,
      },
      {
        key: 'apiType',
        label: t('dsh.provider.apiType', { defaultValue: 'API 类型' }),
        value: api,
        emptyText: t('common.provider.notConfigured'),
      },
      // A catalog route can also carry a user credential (a ref or a dsh
      // sign-in record); only a catalog route with neither hides the field,
      // because its auth is resolved inside the adapter.
      ...((!isBuiltInChannel || provider.apiKeyEnv || provider.credentialExists) ? [{
        key: 'credential',
        label: t('dsh.provider.providerApiKey', { defaultValue: 'API Key' }),
        value: provider.credentialExists ? MASKED_CREDENTIAL : '',
        emptyText: t('common.provider.notConfigured'),
      }] : []),
    ],
  }, {
    key: 'catalog',
    content: (
      <ProviderModelSection
        providerId={provider.providerKey}
        modelSection={modelSection}
        appearance="detail"
      />
    ),
  }];

  return (
    <ProviderCompactCard
      provider={props.provider}
      subtitle={[
        { value: props.provider.sdkName ?? 'dsh' },
        ...(defaultModelName
          ? [{ label: t('common.model.currentPrimary'), value: defaultModelName }]
          : []),
      ]}
      actionPlacement="subtitle"
      providerState={props.providerState}
      actions={props.actions}
      nameTags={nameTags}
      extraMenuItems={onTestModels ? [{
        key: 'model-test',
        label: t('dsh.connectivity.button', { defaultValue: '连通性测试' }),
        disabled: testModelsDisabled,
        onClick: onTestModels,
      }] : undefined}
      detail={{
        title: <ProviderNameLink name={props.provider.name} baseUrl={baseUrl} />,
        statusTags: nameTags,
        sections: detailSections,
        secondaryActions,
      }}
    />
  );
};

export default DshProviderCard;
