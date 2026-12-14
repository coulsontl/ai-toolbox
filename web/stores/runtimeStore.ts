import { create } from 'zustand';
import { invoke } from '@tauri-apps/api/core';
import {
  DESKTOP_RUNTIME_CAPABILITIES,
  SERVER_RUNTIME_CAPABILITIES,
  isWebRuntime,
  setCachedRuntimeCapabilities,
  type RuntimeCapabilities,
} from '../platform/runtimeCapabilities';
import {
  buildPanelAuthHeaders,
  setPanelToken,
  notifyPanelAuthExpired,
  PANEL_AUTH_REQUIRED_EVENT,
} from '../platform/web-shim/session';
import {
  connectEventStream,
  disconnectEventStream,
} from '../platform/web-shim/event';

export class PanelAuthError extends Error {
  status: number;
  code?: string;
  retryAfterSeconds?: number;

  constructor(
    message: string,
    status: number,
    code?: string,
    retryAfterSeconds?: number,
  ) {
    super(message);
    this.name = 'PanelAuthError';
    this.status = status;
    this.code = code;
    this.retryAfterSeconds = retryAfterSeconds;
  }
}

interface PanelStatusResponse {
  runtimeMode?: 'server';
  initialized?: boolean;
  authenticated?: boolean;
  username?: string;
  capabilities?: Partial<RuntimeCapabilities>;
}

interface PanelAuthSuccessResponse {
  ok?: boolean;
  username?: string;
  token?: string;
}

interface RuntimeState {
  runtimeMode: 'desktop' | 'server';
  capabilities: RuntimeCapabilities;
  statusLoaded: boolean;
  statusLoading: boolean;
  statusError: string | null;
  initialized: boolean;
  authenticated: boolean;
  username: string | null;
  sessionExpired: boolean;

  initRuntime: () => Promise<void>;
  refreshStatus: () => Promise<void>;
  setupAdmin: (username: string, password: string) => Promise<void>;
  login: (username: string, password: string) => Promise<void>;
  logout: () => Promise<void>;
  changePassword: (currentPassword: string, newPassword: string) => Promise<void>;
  handleAuthRequired: () => void;
  clearSessionExpired: () => void;
}

const parseJsonSafe = async <T>(response: Response): Promise<T | null> => {
  try {
    return (await response.json()) as T;
  } catch {
    return null;
  }
};

const parseRetryAfter = (response: Response, payload: Record<string, unknown> | null): number | undefined => {
  const fromPayload = payload?.retryAfterSeconds ?? payload?.retry_after_seconds;
  if (typeof fromPayload === 'number' && Number.isFinite(fromPayload)) {
    return fromPayload;
  }
  const header = response.headers?.get?.('retry-after');
  if (header) {
    const parsed = Number(header);
    if (Number.isFinite(parsed)) return parsed;
  }
  return undefined;
};

const toPanelAuthError = async (response: Response, fallback: string): Promise<PanelAuthError> => {
  const payload = await parseJsonSafe<Record<string, unknown>>(response);
  const message = typeof payload?.error === 'string' && payload.error
    ? payload.error
    : fallback;
  const code = typeof payload?.code === 'string' ? payload.code : undefined;
  return new PanelAuthError(
    message,
    response.status,
    code,
    parseRetryAfter(response, payload),
  );
};

const panelFetch = async (
  input: string,
  init: RequestInit = {},
): Promise<Response> => fetch(input, {
  credentials: 'include',
  ...init,
  headers: {
    ...(init.body ? { 'Content-Type': 'application/json' } : {}),
    ...buildPanelAuthHeaders(),
    ...(init.headers as Record<string, string> | undefined),
  },
});

const mergedServerCapabilities = (
  partial?: Partial<RuntimeCapabilities>,
): RuntimeCapabilities => ({
  ...SERVER_RUNTIME_CAPABILITIES,
  ...(partial ?? {}),
  runtimeMode: 'server',
});

let runtimeInitPromise: Promise<void> | null = null;
let authRequiredListenerBound = false;

export const useRuntimeStore = create<RuntimeState>()((set, get) => ({
  runtimeMode: isWebRuntime() ? 'server' : 'desktop',
  capabilities: isWebRuntime()
    ? { ...SERVER_RUNTIME_CAPABILITIES }
    : { ...DESKTOP_RUNTIME_CAPABILITIES },
  statusLoaded: false,
  statusLoading: false,
  statusError: null,
  initialized: isWebRuntime() ? false : true,
  authenticated: isWebRuntime() ? false : true,
  username: null,
  sessionExpired: false,

  initRuntime: async () => {
    if (runtimeInitPromise) {
      return runtimeInitPromise;
    }
    runtimeInitPromise = (async () => {
      const web = isWebRuntime();
      if (!web) {
        set({ runtimeMode: 'desktop', statusLoading: true, statusError: null });
        let capabilities: RuntimeCapabilities = { ...DESKTOP_RUNTIME_CAPABILITIES };
        try {
          const fetched = await invoke<Partial<RuntimeCapabilities>>('get_runtime_capabilities');
          capabilities = {
            ...DESKTOP_RUNTIME_CAPABILITIES,
            ...(fetched ?? {}),
            runtimeMode: 'desktop',
          };
        } catch (error) {
          // Desktop capability fetch must never block startup.
          console.warn('Failed to load runtime capabilities, using desktop defaults:', error);
        }
        setCachedRuntimeCapabilities(capabilities);
        set({
          runtimeMode: 'desktop',
          capabilities,
          statusLoaded: true,
          statusLoading: false,
          statusError: null,
          initialized: true,
          authenticated: true,
        });
        return;
      }

      if (!authRequiredListenerBound && typeof window !== 'undefined') {
        authRequiredListenerBound = true;
        window.addEventListener(PANEL_AUTH_REQUIRED_EVENT, () => {
          get().handleAuthRequired();
        });
      }
      await get().refreshStatus();
    })();
    try {
      await runtimeInitPromise;
    } finally {
      runtimeInitPromise = null;
    }
  },

  refreshStatus: async () => {
    if (!isWebRuntime()) {
      await get().initRuntime();
      return;
    }
    set({ statusLoading: true, statusError: null, runtimeMode: 'server' });
    try {
      const response = await fetch('/api/panel/status', {
        method: 'GET',
        credentials: 'include',
      });
      if (!response.ok) {
        throw new Error(`Failed to load panel status (HTTP ${response.status})`);
      }
      const payload = (await response.json()) as PanelStatusResponse;
      const capabilities = mergedServerCapabilities(payload.capabilities);
      setCachedRuntimeCapabilities(capabilities);
      const authenticated = Boolean(payload.authenticated);
      set({
        runtimeMode: 'server',
        capabilities,
        statusLoaded: true,
        statusLoading: false,
        statusError: null,
        initialized: Boolean(payload.initialized),
        authenticated,
        username: payload.username ?? null,
        sessionExpired: false,
      });
      if (authenticated) {
        connectEventStream();
      } else {
        disconnectEventStream();
      }
    } catch (error) {
      set({
        statusLoaded: false,
        statusLoading: false,
        statusError: error instanceof Error ? error.message : String(error),
        initialized: get().initialized,
        authenticated: false,
      });
      disconnectEventStream();
    }
  },

  setupAdmin: async (username, password) => {
    const response = await panelFetch('/api/panel/setup', {
      method: 'POST',
      body: JSON.stringify({ username, password }),
    });
    if (!response.ok) {
      throw await toPanelAuthError(response, 'Setup failed');
    }
    const payload = (await parseJsonSafe<PanelAuthSuccessResponse>(response)) ?? { ok: true };
    setPanelToken(payload.token);
    set({
      initialized: true,
      authenticated: true,
      username: payload.username ?? username,
      sessionExpired: false,
      statusError: null,
    });
    connectEventStream();
  },

  login: async (username, password) => {
    const response = await panelFetch('/api/panel/login', {
      method: 'POST',
      body: JSON.stringify({ username, password }),
    });
    if (!response.ok) {
      throw await toPanelAuthError(response, 'Login failed');
    }
    const payload = (await parseJsonSafe<PanelAuthSuccessResponse>(response)) ?? { ok: true };
    setPanelToken(payload.token);
    set({
      initialized: true,
      authenticated: true,
      username: payload.username ?? username,
      sessionExpired: false,
      statusError: null,
    });
    connectEventStream();
  },

  logout: async () => {
    try {
      await panelFetch('/api/panel/logout', { method: 'POST', body: '{}' });
    } catch (error) {
      console.warn('Panel logout request failed:', error);
    } finally {
      setPanelToken(null);
      disconnectEventStream();
      set({
        authenticated: false,
        username: null,
        sessionExpired: false,
      });
    }
  },

  changePassword: async (currentPassword, newPassword) => {
    const response = await panelFetch('/api/panel/change-password', {
      method: 'POST',
      body: JSON.stringify({ currentPassword, newPassword }),
    });
    if (!response.ok) {
      throw await toPanelAuthError(response, 'Change password failed');
    }
  },

  handleAuthRequired: () => {
    setPanelToken(null);
    disconnectEventStream();
    set({
      authenticated: false,
      username: null,
      sessionExpired: true,
    });
    notifyPanelAuthExpired();
  },

  clearSessionExpired: () => {
    set({ sessionExpired: false });
  },
}));
