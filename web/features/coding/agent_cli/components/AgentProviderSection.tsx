import React from 'react';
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
} from '@dnd-kit/sortable';
import { restrictToVerticalAxis, restrictToWindowEdges } from '@dnd-kit/modifiers';
import ProviderListSection from '@/features/coding/shared/ProviderListSection';
import type {
  ProviderBatchSelection,
  ProviderSortMode,
} from '@/features/coding/shared/providerList';
import type { ProviderViewMode } from '@/features/coding/shared/providerList/useProviderListViewPrefs';

/**
 * Agent providers store `createdAt`, so the toolbar can offer creation order.
 * The shared "basic" preset is for file-based CLIs whose `recent` mode has no
 * timestamp to read; agent rows would sort by nothing.
 */
export const AGENT_PROVIDER_SORT_MODES: readonly ProviderSortMode[] = ['custom', 'created', 'name'];

export interface AgentProviderSectionProps {
  agentId: string;
  collapsed: boolean;
  onCollapsedChange: (collapsed: boolean) => void;
  providerCount: number;
  visibleCount: number;
  batch: ProviderBatchSelection<string>;
  batchSelectableIds: string[];
  keyword: string;
  onKeywordChange: (keyword: string) => void;
  sortMode: ProviderSortMode;
  onSortModeChange: (mode: ProviderSortMode) => void;
  dragSortEnabled: boolean;
  onBatchTest?: () => void;
  batchTesting: boolean;
  batchTestDisabled: boolean;
  batchTestDisabledReason: string;
  /** Omit for modes without one applied provider (`multi_catalog`). */
  locateProviderId?: string;
  viewMode: ProviderViewMode;
  onViewModeChange: (mode: ProviderViewMode) => void;
  onOpenCommonConfig?: () => void;
  onAddProvider: () => void;
  onPluginProviderChanged: () => void;
  emptyTextHint: React.ReactNode;
  hint?: React.ReactNode;
  alwaysVisible?: React.ReactNode;
  canDragProviders: boolean;
  sortableItemIds: string[];
  onDragEnd: (event: DragEndEvent) => void;
  hasItems: boolean;
  children: React.ReactNode;
}

/**
 * The provider list shell plus its drag context.
 *
 * One context serves both layouts; only the sorting strategy and the drag
 * modifiers change with `viewMode`. Keeping it out of the page leaves the page
 * as the capability-slot assembly shell.
 */
const AgentProviderSection: React.FC<AgentProviderSectionProps> = ({
  agentId,
  collapsed,
  onCollapsedChange,
  providerCount,
  visibleCount,
  batch,
  batchSelectableIds,
  keyword,
  onKeywordChange,
  sortMode,
  onSortModeChange,
  dragSortEnabled,
  onBatchTest,
  batchTesting,
  batchTestDisabled,
  batchTestDisabledReason,
  locateProviderId,
  viewMode,
  onViewModeChange,
  onOpenCommonConfig,
  onAddProvider,
  onPluginProviderChanged,
  emptyTextHint,
  hint,
  alwaysVisible,
  canDragProviders,
  sortableItemIds,
  onDragEnd,
  hasItems,
  children,
}) => {
  const sensors = useSensors(
    useSensor(PointerSensor, {
      activationConstraint: { distance: 8 },
    }),
    useSensor(KeyboardSensor, {
      coordinateGetter: sortableKeyboardCoordinates,
    }),
  );

  return (
    <ProviderListSection
      sectionId={`agent-cli-${agentId}-providers`}
      collapsed={collapsed}
      onCollapsedChange={onCollapsedChange}
      providerCount={providerCount}
      visibleCount={visibleCount}
      batch={batch}
      batchSelectableIds={batchSelectableIds}
      keyword={keyword}
      onKeywordChange={onKeywordChange}
      sortMode={sortMode}
      sortModes={AGENT_PROVIDER_SORT_MODES}
      onSortModeChange={onSortModeChange}
      dragDisabledBySort={dragSortEnabled && sortMode !== 'custom'}
      onBatchTest={onBatchTest}
      batchTesting={batchTesting}
      batchTestDisabled={batchTestDisabled}
      batchTestDisabledReason={batchTestDisabledReason}
      locateProviderId={locateProviderId}
      viewMode={viewMode}
      onViewModeChange={onViewModeChange}
      onOpenCommonConfig={onOpenCommonConfig}
      onAddProvider={onAddProvider}
      pluginCliKey={`agent:${agentId}`}
      onPluginProviderChanged={onPluginProviderChanged}
      emptyTextHint={emptyTextHint}
      hint={hint}
      // The account card is also a member of `children`; the empty and
      // search-empty branches replace `children` wholesale, so a managed card
      // that only lived there would vanish exactly when it is the list's last
      // member.
      alwaysVisible={alwaysVisible}
    >
      {hasItems ? (
        <DndContext
          sensors={canDragProviders ? sensors : []}
          collisionDetection={closestCenter}
          onDragEnd={onDragEnd}
          modifiers={[viewMode === 'card' ? restrictToWindowEdges : restrictToVerticalAxis]}
        >
          <SortableContext
            items={sortableItemIds}
            strategy={viewMode === 'card' ? rectSortingStrategy : verticalListSortingStrategy}
          >
            {children}
          </SortableContext>
        </DndContext>
      ) : null}
    </ProviderListSection>
  );
};

export default AgentProviderSection;
