/**
 * Web shim session state for the panel authentication cookie fallback.
 *
 * The server sets an HttpOnly cookie; in addition it may return a token the
 * shim sends back as `x-panel-token`. Refreshing is single-flight so a burst
 * of concurrent 401s only triggers one `POST /api/panel/refresh`.
 */

export const PANEL_AUTH_REQUIRED_EVENT = 'panel-auth-required';
export const PANEL_AUTH_EXPIRED_EVENT = 'panel-auth-expired';
export const PANEL_TOKEN_HEADER = 'x-panel-token';

let panelToken: string | null = null;
let refreshInFlight: Promise<boolean> | null = null;

export const getPanelToken = (): string | null => panelToken;

export const setPanelToken = (token: string | null | undefined): void => {
  panelToken = token ?? null;
};

export const buildPanelAuthHeaders = (
  base?: Record<string, string>,
): Record<string, string> => {
  const headers: Record<string, string> = { ...(base ?? {}) };
  if (panelToken) {
    headers[PANEL_TOKEN_HEADER] = panelToken;
  }
  return headers;
};

const dispatchPanelEvent = (name: string, detail?: unknown): void => {
  if (typeof window === 'undefined' || typeof window.dispatchEvent !== 'function') {
    return;
  }
  try {
    window.dispatchEvent(new CustomEvent(name, { detail }));
  } catch {
    // CustomEvent may be unavailable in minimal test environments.
  }
};

export const notifyPanelAuthRequired = (reason: string = 'expired'): void => {
  dispatchPanelEvent(PANEL_AUTH_REQUIRED_EVENT, { reason });
};

export const notifyPanelAuthExpired = (): void => {
  dispatchPanelEvent(PANEL_AUTH_EXPIRED_EVENT);
};

/**
 * Try to renew the panel session. Resolves `true` when the refresh request
 * succeeded, `false` otherwise. Only one request runs at a time.
 */
export const refreshPanelSession = (): Promise<boolean> => {
  if (refreshInFlight) {
    return refreshInFlight;
  }
  refreshInFlight = (async () => {
    try {
      const response = await fetch('/api/panel/refresh', {
        method: 'POST',
        credentials: 'include',
        headers: buildPanelAuthHeaders({ 'Content-Type': 'application/json' }),
        body: '{}',
      });
      if (!response.ok) {
        return false;
      }
      let token: string | undefined;
      try {
        const payload = (await response.json()) as { ok?: boolean; token?: string };
        if (!payload?.ok) {
          return false;
        }
        token = payload.token;
      } catch {
        return false;
      }
      setPanelToken(token);
      return true;
    } catch {
      return false;
    } finally {
      refreshInFlight = null;
    }
  })();
  return refreshInFlight;
};

export const resetPanelSessionForTests = (): void => {
  panelToken = null;
  refreshInFlight = null;
};
