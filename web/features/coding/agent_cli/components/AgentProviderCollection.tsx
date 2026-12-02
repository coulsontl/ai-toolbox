import React from 'react';
import type { ProviderBatchSelection } from '@/features/coding/shared/providerList';
import type { ProviderViewMode } from '@/features/coding/shared/providerList/useProviderListViewPrefs';
import { ProviderCardGrid } from '@/features/coding/shared/providerCardView';
import type { AgentCardStyle, AgentProviderMode } from '@/services/pluginAgentsApi';
import AgentProviderCard from './AgentProviderCard';
import type { AgentProviderCardHandlers } from './AgentProviderCard';
import type { AgentProviderListItem } from '../hooks/useAgentProviderCollection';

export interface AgentProviderCollectionProps {
  items: AgentProviderListItem[];
  viewMode: ProviderViewMode;
  cardStyle: AgentCardStyle;
  supportsModelFetch: boolean;
  modelManagement: boolean;
  providerMode: AgentProviderMode;
  gatewayProtocol: string;
  statusDirect: boolean;
  gatewayRunning: boolean;
  localizedToolName: string;
  takeoverActive: boolean;
  canDragProviders: boolean;
  batch: ProviderBatchSelection<string>;
  busyProviderId: string | null;
  applyingProviderId: string | null;
  takeoverBusy: boolean;
  modelSelectionProviderId: string | null;
  selectedModelIdsByProvider: Record<string, string[]>;
  handlers: AgentProviderCardHandlers;
  detectOfficialCard: React.ReactNode;
  managedOfficialCard: React.ReactNode;
}

/**
 * Renders the provider collection in either layout. Provider rows go through
 * `AgentProviderCard`; the two official-account members are pre-built by the
 * page because their actions live in a different hook.
 */
const AgentProviderCollection: React.FC<AgentProviderCollectionProps> = ({
  items,
  viewMode,
  cardStyle,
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
  busyProviderId,
  applyingProviderId,
  takeoverBusy,
  modelSelectionProviderId,
  selectedModelIdsByProvider,
  handlers,
  detectOfficialCard,
  managedOfficialCard,
}) => {
  const renderItem = (item: AgentProviderListItem) => {
    if (item.kind === 'official') {
      return managedOfficialCard;
    }
    if (item.kind === 'detect-official') {
      return detectOfficialCard;
    }
    return (
      <AgentProviderCard
        provider={item.provider}
        cardStyle={cardStyle}
        viewMode={viewMode}
        supportsModelFetch={supportsModelFetch}
        modelManagement={modelManagement}
        providerMode={providerMode}
        gatewayProtocol={gatewayProtocol}
        statusDirect={statusDirect}
        gatewayRunning={gatewayRunning}
        localizedToolName={localizedToolName}
        takeoverActive={takeoverActive}
        canDragProviders={canDragProviders}
        batch={batch}
        busy={busyProviderId === item.provider.id}
        takeoverBusy={takeoverBusy}
        applying={applyingProviderId === item.provider.id}
        modelSelectionMode={modelSelectionProviderId === item.provider.id}
        selectedModelIds={selectedModelIdsByProvider[item.provider.id] ?? []}
        handlers={handlers}
      />
    );
  };

  if (viewMode === 'card') {
    return (
      <ProviderCardGrid
        items={items}
        getKey={(item) => (item.kind === 'provider' ? item.provider.id : item.kind)}
        renderItem={renderItem}
      />
    );
  }

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
      {items.map((item) => (
        <React.Fragment key={item.kind === 'provider' ? item.provider.id : item.kind}>
          {renderItem(item)}
        </React.Fragment>
      ))}
    </div>
  );
};

export default AgentProviderCollection;
