import React from 'react';
import { App } from 'antd';
import type { DragEndEvent } from '@dnd-kit/core';
import { arrayMove } from '@dnd-kit/sortable';
import {
  deleteAgentProvider,
  reorderAgentProviders,
  setPluginAgentOfficialAccountIndex,
  type AgentProvider,
} from '@/services/pluginAgentsApi';
import {
  filterProviderItems,
  sortProviderItems,
  useProviderBatchSelection,
  type ProviderSortMode,
} from '@/features/coding/shared/providerList';

/**
 * Sortable id of the managed official-account card.
 *
 * The card is not a provider row, so it has no id of its own to sort by; this
 * sentinel stands in for it in the one ordering that mixes the two.
 */
export const OFFICIAL_ACCOUNT_CARD_ID = 'agent-official-account';

/**
 * One cell of the provider collection: an official-account card is listed with
 * the providers but is not a provider — it never joins batch operations. In
 * `managed` mode the card is sortable (it persists its slot via
 * `officialAccountIndex`); the older `detect` card stays a read-only member.
 */
export type AgentProviderListItem =
  | { kind: 'official' }
  | { kind: 'detect-official' }
  | { kind: 'provider'; provider: AgentProvider };

export interface UseAgentProviderCollectionOptions {
  agentId: string;
  providers: AgentProvider[];
  setProviders: React.Dispatch<React.SetStateAction<AgentProvider[]>>;
  officialAccountIndex: number;
  setOfficialAccountIndex: React.Dispatch<React.SetStateAction<number>>;
  showManagedOfficialCard: boolean;
  keyword: string;
  sortMode: ProviderSortMode;
  loadAll: (silent?: boolean) => Promise<void>;
}

/**
 * Filtering, sorting, batch selection and the merged provider /
 * official-account ordering. The sentinel `OFFICIAL_ACCOUNT_CARD_ID` is
 * persisted through `plugins_agents_set_official_account_index`.
 */
export function useAgentProviderCollection({
  agentId,
  providers,
  setProviders,
  officialAccountIndex,
  setOfficialAccountIndex,
  showManagedOfficialCard,
  keyword,
  sortMode,
  loadAll,
}: UseAgentProviderCollectionOptions) {
  const { message } = App.useApp();

  const filteredProviders = React.useMemo(() => {
    const matched = filterProviderItems(providers, keyword, (provider) => [
      provider.name,
      provider.baseUrl,
      provider.defaultModel,
      provider.notes,
    ]);
    // Agent providers carry `createdAt` (stored by the runtime); there is no
    // last-used timestamp, so the toolbar offers "created" instead of the
    // file-based preset's unused "recent".
    return sortProviderItems(matched, sortMode, {
      name: (provider) => provider.name,
      createdAt: (provider) => provider.createdAt ?? undefined,
    });
  }, [keyword, providers, sortMode]);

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
  if (showManagedOfficialCard) {
    listItems.splice(Math.min(officialAccountSlot, listItems.length), 0, { kind: 'official' });
  }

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

  return {
    filteredProviders,
    sortableItemIds,
    batchSelectableIds,
    batch,
    officialAccountSlot,
    listItems,
    handleProviderDragEnd,
  };
}
