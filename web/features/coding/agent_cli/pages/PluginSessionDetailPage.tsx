import React from 'react';
import { Empty, Spin } from 'antd';
import { useTranslation } from 'react-i18next';
import { useLocation } from 'react-router-dom';

import SessionDetailPage from '@/features/coding/shared/sessionManager/detail/SessionDetailPage';
import { isSessionTool } from '@/features/coding/shared/sessionManager';
import type { SessionToolRef } from '@/features/coding/shared/sessionManager';
import { listPluginAgents } from '@/services/pluginAgentsApi';

import { agentIdFromPluginSessionPath, buildPluginSessionDetailPath } from '../utils/agentRoute';

/**
 * Session detail for a plugin agent, rendered on the plugin route tree.
 *
 * The agent id comes from the pathname rather than `useParams`: `KeepAliveOutlet`
 * renders this component directly for a cached static route, so React Router's
 * match params are not available here.
 */
const PluginSessionDetailPage: React.FC = () => {
  const { t } = useTranslation();
  const location = useLocation();
  const agentId = React.useMemo(
    () => agentIdFromPluginSessionPath(location.pathname),
    [location.pathname],
  );
  const [sessionTool, setSessionTool] = React.useState<SessionToolRef | null>(null);
  const [loading, setLoading] = React.useState(true);

  React.useEffect(() => {
    let disposed = false;
    setLoading(true);
    setSessionTool(null);

    if (!agentId) {
      setLoading(false);
      return undefined;
    }

    const loadAgent = async () => {
      try {
        const pluginList = await listPluginAgents();
        if (disposed) {
          return;
        }
        const agent = pluginList.agents.find((entry) => entry.id === agentId);
        // Declared roots win: the same `agent:<id>` identity the list panel
        // uses. The backend rejects every write for `agent:*` sessions, so the
        // detail is always read-only regardless of what the manifest declares.
        const declaredTool = agent?.sessions?.hasRoots
          ? (`agent:${agent.id}` as const)
          : agent?.capabilities?.sessionTool;
        if (isSessionTool(declaredTool)) {
          setSessionTool(declaredTool);
        }
      } catch {
        // The error state below covers both a failed load and an agent that
        // declares no session tool.
      } finally {
        if (!disposed) {
          setLoading(false);
        }
      }
    };

    void loadAgent();
    return () => {
      disposed = true;
    };
  }, [agentId]);

  if (loading) {
    return (
      <div style={{ padding: 32, textAlign: 'center' }}>
        <Spin />
      </div>
    );
  }

  if (!sessionTool || !agentId) {
    return <Empty description={t('common.error')} />;
  }

  return (
    <SessionDetailPage
      tool={sessionTool}
      readOnly
      basePath={`/coding/agent/${encodeURIComponent(agentId)}`}
      buildDetailPath={(sourcePath, subagentSourcePath) => (
        buildPluginSessionDetailPath(agentId, sourcePath, subagentSourcePath)
      )}
    />
  );
};

export default PluginSessionDetailPage;
