import React from 'react';
import { listen } from '@tauri-apps/api/event';
import { useTranslation } from 'react-i18next';
import { listInstalledPlugins, listPluginPanels } from '@/services';
import {
  diagnoseAgent,
  getAgentTakeoverStatus,
  listAgentProviders,
  listPluginAgents,
  type AgentCliInfo,
  type AgentDiagnosticNotice,
  type AgentProvider,
  type AgentTakeoverStatus,
} from '@/services/pluginAgentsApi';
import { useAgentOfficialAccounts } from './useAgentOfficialAccounts';
import { useAntigravityProcessNotice } from './useAntigravityProcessNotice';

/**
 * Agent-scoped data for the generic plugin CLI page: manifest, providers,
 * takeover status, diagnostics, installed panels and both official-account
 * modes. `loadAll(true)` is the silent refresh used after every write.
 */
export function useAgentCliData(agentId: string) {
  const { t } = useTranslation();
  const [agent, setAgent] = React.useState<AgentCliInfo | null>(null);
  const [providers, setProviders] = React.useState<AgentProvider[]>([]);
  const [status, setStatus] = React.useState<AgentTakeoverStatus | null>(null);
  const [diagnostics, setDiagnostics] = React.useState<AgentDiagnosticNotice[]>([]);
  /** Provider cards above the official-account card; UI state, not the agent's. */
  const [officialAccountIndex, setOfficialAccountIndex] = React.useState(0);
  const [panels, setPanels] = React.useState<Awaited<ReturnType<typeof listPluginPanels>>>([]);
  const [installedPlugins, setInstalledPlugins] = React.useState<
    Awaited<ReturnType<typeof listInstalledPlugins>>
  >([]);
  const [loading, setLoading] = React.useState(true);
  const [loadError, setLoadError] = React.useState('');
  /**
   * Bumped after every successful reload. The global-prompt section owns its
   * own list, so a sibling page / tray prompt write (delivered as
   * `config-changed`) needs a signal to refetch it without remounting the page.
   */
  const [configVersion, setConfigVersion] = React.useState(0);
  /**
   * Generation of the newest `loadAll`. A slow response (or a `config-changed`
   * refresh racing an explicit reload) must never overwrite the rows a newer
   * request already wrote.
   */
  const requestSeqRef = React.useRef(0);
  /** The page Body is keyed by agent id and remounts; never write after that. */
  const mountedRef = React.useRef(false);

  React.useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  // Only the native Antigravity managed-account driver owns `agy` / desktop
  // processes; the hook stays inert (and the page hides the setting) for every
  // other agent.
  const antigravityProcessControlAvailable =
    agent?.capabilities?.officialAccounts?.mode === 'managed'
    && agent?.capabilities?.officialAccounts?.tool === 'antigravity';
  const antigravityProcess = useAntigravityProcessNotice({
    agentId,
    enabled: antigravityProcessControlAvailable,
  });

  const official = useAgentOfficialAccounts({
    agentId,
    agent,
    onAntigravitySwitchOutcome: antigravityProcess.handleAccountSwitchProcessOutcome,
  });

  const loadAll = React.useCallback(async (silent = false) => {
    if (!agentId) {
      setLoadError(t('agentCli.notFound'));
      setLoading(false);
      return;
    }
    const requestSeq = requestSeqRef.current + 1;
    requestSeqRef.current = requestSeq;
    const isCurrent = () => mountedRef.current && requestSeqRef.current === requestSeq;
    if (!silent) {
      setLoading(true);
    }
    try {
      const pluginList = await listPluginAgents();
      if (!isCurrent()) {
        return;
      }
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
      if (!isCurrent()) {
        return;
      }
      setProviders(nextProviders);
      setStatus(nextStatus);
      setPanels(nextPanels);
      setInstalledPlugins(nextPlugins);
      setDiagnostics(nextDiagnostics);
      setOfficialAccountIndex(nextAgent?.officialAccountIndex ?? 0);
      // Official-account failures stay inside their card; neither call rejects.
      await Promise.all([
        official.loadDetectStatus(nextAgent),
        official.loadManagedOfficialAccounts(nextAgent),
      ]);
      if (isCurrent()) {
        // Every successful reload — initial, manual refresh, sibling write or
        // tray `config-changed` — re-reads page data; the prompt section
        // follows the same generation so sibling/tray prompt edits sync.
        setConfigVersion((version) => version + 1);
      }
    } catch (error) {
      if (isCurrent()) {
        setLoadError(error instanceof Error ? error.message : String(error));
      }
    } finally {
      if (isCurrent()) {
        setLoading(false);
      }
    }
  }, [agentId, official.loadDetectStatus, official.loadManagedOfficialAccounts, t]);

  React.useEffect(() => {
    void loadAll();
  }, [loadAll]);

  // Provider saves from a sibling page that shares this agent's provider scope
  // (or a system-tray click) emit `config-changed`; starting or stopping the
  // local gateway emits `gateway-running-changed`. Both reload silently, so the
  // list — and the apply/proxy buttons' enabled state — follow without a manual
  // refresh.
  React.useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    const subscribe = (eventName: string) => {
      void listen(eventName, () => {
        if (!disposed) {
          void loadAll(true);
        }
      }).then((dispose) => {
        if (disposed) {
          dispose();
        } else {
          unlisteners.push(dispose);
        }
      });
    };
    subscribe('config-changed');
    subscribe('gateway-running-changed');
    return () => {
      disposed = true;
      unlisteners.forEach((unlisten) => unlisten());
    };
  }, [loadAll]);

  return {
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
  };
}
