import type { SessionTool, SessionToolRef } from './types';
import { isStaticSessionTool } from './types';

export const SESSION_DETAIL_ROUTE_SUFFIX = '/sessions/detail';
export const SESSION_MANAGER_REFRESH_EVENT = 'session-manager-refresh';

export interface SessionDetailRouteParams {
  sourcePath: string;
  subagentSourcePath?: string;
}

export interface SessionManagerRefreshEventDetail {
  tool: SessionToolRef;
}

const SESSION_TOOL_BASE_PATH: Record<SessionTool, string> = {
  claudecode: '/coding/claudecode',
  claudedesktop: '/coding/claudedesktop',
  codex: '/coding/codex',
  grok: '/coding/grok',
  kimi: '/coding/kimi',
  geminicli: '/coding/geminicli',
  // The native Antigravity tabs were removed; both the CLI (`antigravity`) and
  // the App (`antigravity_app`) sessions live on the plugin route tree. These
  // entries are type-safe fallbacks, not static detail routes — plugin pages
  // pass their own `detailPathBuilder` to `/coding/agent-session/:agentId`.
  antigravity: '/coding/agent',
  antigravity_app: '/coding/agent',
  zcode: '/coding/zcode',
  openclaw: '/coding/openclaw',
  opencode: '/coding/opencode',
  pi: '/coding/pi',
  oh_my_pi: '/coding/oh-my-pi',
  omo_native: '/coding/omo-native',
  hermes: '/coding/hermes',
  dsh: '/coding/dsh',
  workbuddy: '/coding/workbuddy',
  codebuddy: '/coding/codebuddy',
};

/** Plugin agents live on the generic plugin route tree (`/coding/agent`). */
export const getSessionToolBasePath = (tool: SessionToolRef) => (
  isStaticSessionTool(tool) ? SESSION_TOOL_BASE_PATH[tool] : '/coding/agent'
);

export const getSessionDetailRoutePath = (tool: SessionToolRef) => (
  `${getSessionToolBasePath(tool)}${SESSION_DETAIL_ROUTE_SUFFIX}`
);

export const buildSessionDetailPath = (
  tool: SessionToolRef,
  sourcePath: string,
  subagentSourcePath?: string,
) => {
  const params = new URLSearchParams();
  params.set('sourcePath', sourcePath);
  if (subagentSourcePath) {
    params.set('subagentSourcePath', subagentSourcePath);
  }
  return `${getSessionDetailRoutePath(tool)}?${params.toString()}`;
};

export const parseSessionDetailSearchParams = (
  searchParams: URLSearchParams,
): SessionDetailRouteParams | null => {
  const sourcePath = searchParams.get('sourcePath');
  if (!sourcePath) {
    return null;
  }

  const subagentSourcePath = searchParams.get('subagentSourcePath');
  return subagentSourcePath ? { sourcePath, subagentSourcePath } : { sourcePath };
};

export const dispatchSessionManagerRefresh = (tool: SessionToolRef) => {
  window.dispatchEvent(new CustomEvent<SessionManagerRefreshEventDetail>(
    SESSION_MANAGER_REFRESH_EVENT,
    { detail: { tool } },
  ));
};
