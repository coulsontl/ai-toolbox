const AGENT_ROUTE_PREFIX = '/coding/agent/';

/** Static prefix of the plugin agent's session-detail route. */
export const PLUGIN_SESSION_DETAIL_ROUTE_PREFIX = '/coding/agent-session';
const PLUGIN_SESSION_DETAIL_ROUTE_MATCH_PREFIX = `${PLUGIN_SESSION_DETAIL_ROUTE_PREFIX}/`;

/** Build the detail route for one plugin agent's session. */
export function buildPluginSessionDetailPath(
  agentId: string,
  sourcePath: string,
  subagentSourcePath?: string,
): string {
  const params = new URLSearchParams();
  params.set('sourcePath', sourcePath);
  if (subagentSourcePath) {
    params.set('subagentSourcePath', subagentSourcePath);
  }
  return `${PLUGIN_SESSION_DETAIL_ROUTE_PREFIX}/${encodeURIComponent(agentId)}?${params.toString()}`;
}

/** Parse the plugin agent id out of a `/coding/agent-session/:agentId` pathname. */
export function agentIdFromPluginSessionPath(pathname: string): string {
  if (!pathname.startsWith(PLUGIN_SESSION_DETAIL_ROUTE_MATCH_PREFIX)) {
    return '';
  }
  const raw = pathname
    .slice(PLUGIN_SESSION_DETAIL_ROUTE_MATCH_PREFIX.length)
    .split('/')[0];
  try {
    return decodeURIComponent(raw);
  } catch {
    return raw;
  }
}

/** Parse the plugin agent id out of a `/coding/agent/:agentId` pathname. */
export function agentIdFromPathname(pathname: string): string {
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

/**
 * Keep the current agent id while the cached page is hidden behind another
 * route.
 *
 * `KeepAliveOutlet` leaves this page mounted when the user opens a different
 * tab, and `useLocation()` then reports that tab's path (`/coding/antigravity`,
 * …). Replacing the id with `''` recreates every agent-scoped service, and the
 * hidden prompt section immediately calls the backend with `agent:` — which
 * surfaces as a global "operation failed" toast on the tab the user is viewing.
 */
export function resolveAgentId(pathname: string, previousAgentId: string): string {
  return agentIdFromPathname(pathname) || previousAgentId;
}
