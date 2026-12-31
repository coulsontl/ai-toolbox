/**
 * Server-mode panel security API (IP allowlist + dedicated panel entry).
 *
 * Mirrors the auth envelope used by `runtimeStore.panelFetch`: same-origin
 * cookie credentials plus the `x-panel-token` header, with a single-flight
 * session refresh retry on 401 so an expired token never surfaces as a raw
 * unauthorized error.
 */
import {
  buildPanelAuthHeaders,
  notifyPanelAuthRequired,
  refreshPanelSession,
} from '@/platform/web-shim/session';
import type {
  GatewayBruteForceConfig,
  IpBanEntry,
  IpBanSource,
} from './pluginsApi';

export type PanelIpWhitelistScope = 'all' | 'panel' | 'gateway';

export interface PanelIpWhitelistRule {
  cidr: string;
  remark?: string;
}

export interface PanelIpWhitelistConfig {
  enabled: boolean;
  exemptLoopback: boolean;
  scope: PanelIpWhitelistScope;
  rules: PanelIpWhitelistRule[];
  disabledByEnv: boolean;
}

export interface PanelEntryConfig {
  enabled: boolean;
  entryPath: string;
  disabledByEnv: boolean;
}

export interface PanelSecurityConfigResponse {
  currentIp: string;
  trustedProxiesConfigured: boolean;
  ipWhitelist: PanelIpWhitelistConfig;
  panelEntry: PanelEntryConfig;
}

export interface PanelIpWhitelistUpdatePayload {
  enabled: boolean;
  exemptLoopback: boolean;
  scope: PanelIpWhitelistScope;
  rules: PanelIpWhitelistRule[];
}

export interface PanelEntryUpdatePayload {
  enabled: boolean;
  entryPath: string;
}

export interface PanelSecurityBansResponse {
  items: IpBanEntry[];
}

export type PanelLoginBanScope = 'panel' | 'all';

export interface PanelLoginBruteForceConfig {
  enabled: boolean;
  progressiveEnabled: boolean;
  exemptLoopback: boolean;
  /** Failure threshold; backend range 1..=100, default 5. */
  failureThreshold: number;
  /** Base ban length in minutes; range 1..=1440, default 5. */
  baseBanMinutes: number;
  banScope: PanelLoginBanScope;
}

/** Unified server-side IP ban configuration and active ban list. */
export interface PanelIpBanConfigResponse {
  /** Set when `AI_TOOLBOX_IP_BAN_DISABLE=1` temporarily disables bans. */
  disabledByEnv: boolean;
  currentIp: string;
  trustedProxiesConfigured: boolean;
  panelLogin: PanelLoginBruteForceConfig;
  gatewayApi: GatewayBruteForceConfig;
  items: IpBanEntry[];
}

export interface AddPanelManualIpBanInput {
  ip: string;
  /** `null`/omitted means permanent. */
  durationMinutes?: number | null;
  reason?: string | null;
}

export interface PanelSecurityUnbanResponse {
  removed: number;
  items: IpBanEntry[];
}

export class PanelSecurityError extends Error {
  status: number;
  code?: string;

  constructor(message: string, status: number, code?: string) {
    super(message);
    this.name = 'PanelSecurityError';
    this.status = status;
    this.code = code;
  }
}

interface PanelErrorPayload {
  error?: unknown;
  message?: unknown;
}

const parseJsonSafe = async <T>(response: Response): Promise<T | null> => {
  try {
    return (await response.json()) as T;
  } catch {
    return null;
  }
};

const panelSecurityRequest = async <T>(
  path: string,
  init: RequestInit = {},
): Promise<T> => {
  const send = (): Promise<Response> => fetch(path, {
    credentials: 'include',
    ...init,
    headers: {
      ...(init.body ? { 'Content-Type': 'application/json' } : {}),
      ...buildPanelAuthHeaders(),
      ...(init.headers as Record<string, string> | undefined),
    },
  });

  let response = await send();
  if (response.status === 401) {
    const refreshed = await refreshPanelSession();
    if (!refreshed) {
      notifyPanelAuthRequired('refresh-failed');
      throw new PanelSecurityError('Unauthorized', 401);
    }
    response = await send();
    if (response.status === 401) {
      notifyPanelAuthRequired('unauthorized');
      throw new PanelSecurityError('Unauthorized', 401);
    }
  }

  const payload = await parseJsonSafe<T & PanelErrorPayload>(response);
  if (!response.ok) {
    const code = typeof payload?.error === 'string' ? payload.error : undefined;
    const message = typeof payload?.message === 'string' && payload.message
      ? payload.message
      : code || `Request failed (HTTP ${response.status})`;
    throw new PanelSecurityError(message, response.status, code);
  }
  if (!payload) {
    throw new PanelSecurityError('Invalid response', response.status);
  }
  return payload as T;
};

export const getPanelSecurityConfig = async (): Promise<PanelSecurityConfigResponse> =>
  panelSecurityRequest<PanelSecurityConfigResponse>('/api/panel/security');

export const savePanelIpWhitelist = async (
  payload: PanelIpWhitelistUpdatePayload,
): Promise<PanelSecurityConfigResponse> =>
  panelSecurityRequest<PanelSecurityConfigResponse>('/api/panel/security/ip-whitelist', {
    method: 'PUT',
    body: JSON.stringify(payload),
  });

export const savePanelEntry = async (
  payload: PanelEntryUpdatePayload,
): Promise<PanelSecurityConfigResponse> =>
  panelSecurityRequest<PanelSecurityConfigResponse>('/api/panel/security/panel-entry', {
    method: 'PUT',
    body: JSON.stringify(payload),
  });

export const getPanelSecurityBans = async (): Promise<PanelIpBanConfigResponse> =>
  panelSecurityRequest<PanelIpBanConfigResponse>('/api/panel/security/bans');

/** @deprecated Use `getPanelSecurityBans`, which also returns ban policies. */
export const listPanelSecurityBans = async (): Promise<PanelSecurityBansResponse> =>
  getPanelSecurityBans();

export const savePanelLoginBanPolicy = async (
  config: PanelLoginBruteForceConfig,
): Promise<PanelIpBanConfigResponse> =>
  panelSecurityRequest<PanelIpBanConfigResponse>('/api/panel/security/bans/panel-policy', {
    method: 'PUT',
    body: JSON.stringify(config),
  });

export const savePanelGatewayBanPolicy = async (
  config: GatewayBruteForceConfig,
): Promise<PanelIpBanConfigResponse> =>
  panelSecurityRequest<PanelIpBanConfigResponse>('/api/panel/security/bans/gateway-policy', {
    method: 'PUT',
    body: JSON.stringify(config),
  });

export const addPanelManualIpBan = async (
  input: AddPanelManualIpBanInput,
): Promise<PanelIpBanConfigResponse> =>
  panelSecurityRequest<PanelIpBanConfigResponse>('/api/panel/security/bans', {
    method: 'POST',
    body: JSON.stringify(input),
  });

export const unbanPanelSecurityIp = async (
  ip: string,
  source?: IpBanSource,
): Promise<PanelSecurityUnbanResponse> =>
  panelSecurityRequest<PanelSecurityUnbanResponse>('/api/panel/security/bans', {
    method: 'DELETE',
    body: JSON.stringify({ ip, source }),
  });

export const clearPanelSecurityBans = async (): Promise<PanelSecurityUnbanResponse> =>
  panelSecurityRequest<PanelSecurityUnbanResponse>('/api/panel/security/bans', {
    method: 'DELETE',
    body: JSON.stringify({ all: true }),
  });
