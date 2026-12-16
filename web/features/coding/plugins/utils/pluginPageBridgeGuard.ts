/**
 * Pure navigation and bridge-message guards for `PluginPageFrame`.
 *
 * A Magpie page that declares `magpie.page.service` starts on the static
 * plugin entry and immediately hands the iframe over to the plugin's own
 * loopback web UI. That service UI is served by upstream `pagebridge.js`,
 * which does not echo the host nonce, so a service-capable page may load
 * itself a second time on purpose. Pages without a backend-provided
 * `serviceUrl` keep the strict single-load guard.
 */

export type PluginPageLoadDecision = 'entry' | 'service' | 'blocked';

export interface PluginPageLoadGuardInput {
  /** Loopback service URL from `PluginPageSession.serviceUrl`; `null` for static pages. */
  serviceUrl: string | null;
  /** 1-based `onLoad` count for the current iframe document. */
  loadCount: number;
}

/**
 * Decide what one iframe `onLoad` means.
 *
 * - `entry`: the first load is the backend-served plugin entry.
 * - `service`: a service-capable page navigated itself to its local web UI.
 * - `blocked`: a static page navigated away from its trusted entry; the frame
 *   must stop talking to it.
 */
export const resolvePluginPageLoadDecision = (
  input: PluginPageLoadGuardInput,
): PluginPageLoadDecision => {
  if (input.loadCount <= 1) {
    return 'entry';
  }
  return input.serviceUrl ? 'service' : 'blocked';
};

const LOOPBACK_SERVICE_HOSTNAMES = new Set(['127.0.0.1', 'localhost', '[::1]']);

/**
 * Resolve the only origin a `page.service` frame may talk to.
 *
 * The backend already restricts `serviceUrl` to loopback, but the frame must
 * not trust that blindly: a service page is framed with `allow-same-origin`,
 * so its messages carry a real `event.origin`. Anything that is not a
 * loopback http(s) origin, or that would be same-origin with the AI Toolbox
 * window, is treated as "no service".
 */
export const resolveTrustedServiceOrigin = (
  serviceUrl: string | null | undefined,
  hostOrigin: string,
): string | null => {
  if (!serviceUrl) {
    return null;
  }
  let url: URL;
  try {
    url = new URL(serviceUrl);
  } catch {
    return null;
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') {
    return null;
  }
  if (!LOOPBACK_SERVICE_HOSTNAMES.has(url.hostname)) {
    return null;
  }
  if (url.origin === hostOrigin) {
    return null;
  }
  return url.origin;
};

export interface EarlyServiceHelloGuardInput {
  /** Loopback service URL from `PluginPageSession.serviceUrl`; `null` for static pages. */
  serviceUrl: string | null;
  /** Trusted service origin resolved from `serviceUrl`; `null` when unusable. */
  expectedServiceOrigin: string | null;
  /** `MessageEvent.origin` of the incoming message. */
  eventOrigin: string;
  /** True once the static entry page completed its nonce-bearing handshake. */
  entryHandshaken: boolean;
  /** True once the iframe handed over to the page's loopback service UI. */
  inServiceMode: boolean;
  /** Per-document secret embedded in the entry URL fragment. */
  bridgeNonce: string;
  /** Bridge method of the incoming message. */
  method: string | undefined;
  /** `nonce` field of the incoming bridge message, if any. */
  messageNonce: unknown;
}

/**
 * Detect the service UI's first `hello` when it races ahead of the iframe's
 * second `onLoad` (slow styles, fonts or images keep the load event pending).
 * Only the static entry can have handshaken at that point, and upstream
 * `pagebridge.js` sends no nonce, so a nonce-less `hello` arriving after the
 * entry handshake must come from the service document that replaced it.
 */
export const isEarlyServiceHelloMessage = (
  input: EarlyServiceHelloGuardInput,
): boolean => {
  if (!input.serviceUrl || !input.expectedServiceOrigin || !input.bridgeNonce) {
    return false;
  }
  if (!input.entryHandshaken || input.inServiceMode) {
    return false;
  }
  if (input.method !== 'hello') {
    return false;
  }
  if (input.eventOrigin !== input.expectedServiceOrigin) {
    return false;
  }
  return input.messageNonce === undefined || input.messageNonce === null;
};

export interface PluginPageMessageGuardInput {
  /** Loopback service URL from `PluginPageSession.serviceUrl`; `null` for static pages. */
  serviceUrl: string | null;
  /** Trusted service origin resolved from `serviceUrl`; `null` when unusable. */
  expectedServiceOrigin: string | null;
  /** `MessageEvent.origin` of the incoming message. */
  eventOrigin: string;
  /** True once the iframe handed over to the page's loopback service UI. */
  inServiceMode: boolean;
  /** Per-document secret embedded in the entry URL fragment. */
  bridgeNonce: string;
  /** `nonce` field of the incoming bridge message, if any. */
  messageNonce: unknown;
}

/**
 * Decide whether one bridge message may be answered.
 *
 * The static entry must echo the fragment nonce; it is an opaque-origin
 * document (`CSP: sandbox`), so its `event.origin` is `"null"` and the nonce
 * is the credential. Once a service-capable page loads its own UI, every
 * message must come from exactly the trusted loopback origin; nonce-less
 * messages are accepted there because upstream `pagebridge.js` does not know
 * about the host nonce. A present but different nonce is still rejected.
 * `event.source` / `magpie === 1` checks stay in the frame.
 */
export const shouldAcceptPluginPageBridgeMessage = (
  input: PluginPageMessageGuardInput,
): boolean => {
  if (!input.bridgeNonce) {
    return false;
  }
  if (input.inServiceMode) {
    if (!input.serviceUrl || !input.expectedServiceOrigin) {
      return false;
    }
    if (input.eventOrigin !== input.expectedServiceOrigin) {
      return false;
    }
    if (input.messageNonce === undefined || input.messageNonce === null) {
      return true;
    }
    return input.messageNonce === input.bridgeNonce;
  }
  return input.messageNonce === input.bridgeNonce;
};

/**
 * AI Toolbox extension task and channel-quota methods belong to static entry
 * pages and extension tabs; a plugin's own service UI must not drive scheduled
 * tasks or the channel quota bridge.
 */
export const isPluginPageExtensionTaskBridgeAllowed = (inServiceMode: boolean): boolean =>
  !inServiceMode;
