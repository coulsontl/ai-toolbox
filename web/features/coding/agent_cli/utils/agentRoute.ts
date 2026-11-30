const AGENT_ROUTE_PREFIX = '/coding/agent/';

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
