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
  /** Service URL from `PluginPageSession.serviceUrl`; `null` for static pages. */
  serviceUrl: string | null;
  /** 1-based `onLoad` count for the current iframe document. */
  loadCount: number;
  /**
   * Whether `serviceUrl` passed host-side service validation. Defaults to
   * `Boolean(serviceUrl)` so older callers keep their single-load guard.
   */
  hasTrustedService?: boolean;
}

/**
 * Decide what one iframe `onLoad` means.
 *
 * - `entry`: the first load is the backend-served plugin entry.
 * - `service`: a service-capable page navigated itself to its own web UI.
 * - `blocked`: a static page (or a page with an untrusted service URL)
 *   navigated away from its trusted entry; the frame must stop talking to it.
 */
export const resolvePluginPageLoadDecision = (
  input: PluginPageLoadGuardInput,
): PluginPageLoadDecision => {
  if (input.loadCount <= 1) {
    return 'entry';
  }
  const hasTrustedService = input.hasTrustedService ?? Boolean(input.serviceUrl);
  return input.serviceUrl && hasTrustedService ? 'service' : 'blocked';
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

export type PluginPageServiceKind = 'loopback' | 'proxied';

export interface PluginPageServiceTarget {
  kind: PluginPageServiceKind;
  /** `MessageEvent.origin` a service document must carry. */
  eventOrigin: string;
  /** `postMessage` targetOrigin for messages sent into service mode. */
  targetOrigin: string;
  /** Whether the iframe may carry `allow-same-origin`. */
  allowSameOrigin: boolean;
}

const OPAQUE_EVENT_ORIGIN = 'null';
const PROXIED_PLUGIN_SERVICE_URL = '_magpie/service/';
const PROXIED_PLUGIN_SERVICE_PATH_PATTERN = /^\/_plugin\/[0-9a-f]{32}\/_magpie\/service\/$/i;

/**
 * Whether `serviceUrl` names a plugin service reverse-proxied on the panel's
 * own origin (headless/Docker mode). The backend returns the relative
 * `"_magpie/service/"`; the page bridge resolves it to
 * `/_plugin/<32-hex-token>/_magpie/service/`.
 */
export const isProxiedPluginServiceUrl = (
  serviceUrl: string | null | undefined,
): boolean => {
  if (!serviceUrl) {
    return false;
  }
  return serviceUrl === PROXIED_PLUGIN_SERVICE_URL
    || PROXIED_PLUGIN_SERVICE_PATH_PATTERN.test(serviceUrl);
};

/**
 * Classify a plugin service URL and derive the bridge origin policy.
 *
 * Proxied services run on the panel's own host:port, so their iframe must
 * stay sandboxed to scripts only (opaque `"null"` origin, no panel cookies or
 * `/_rpc` access). Loopback services keep their real loopback origin with
 * `allow-same-origin`. Everything else is untrusted.
 */
export const resolvePluginPageServiceTarget = (
  serviceUrl: string | null | undefined,
  hostOrigin: string,
): PluginPageServiceTarget | null => {
  if (isProxiedPluginServiceUrl(serviceUrl)) {
    return {
      kind: 'proxied',
      eventOrigin: OPAQUE_EVENT_ORIGIN,
      targetOrigin: '*',
      allowSameOrigin: false,
    };
  }
  const origin = resolveTrustedServiceOrigin(serviceUrl, hostOrigin);
  if (!origin) {
    return null;
  }
  return {
    kind: 'loopback',
    eventOrigin: origin,
    targetOrigin: origin,
    allowSameOrigin: true,
  };
};

export interface PluginPageFrameOriginPolicy {
  /** Whether the iframe may carry `allow-same-origin`. */
  allowSameOrigin: boolean;
  /** `MessageEvent.origin` the page document must carry. */
  eventOrigin: string;
  /** `postMessage` targetOrigin for messages sent into the frame. */
  targetOrigin: string;
}

export interface PluginPageFrameOriginPolicyInput {
  /** `PluginPageSession.url`; may be absolute or relative to the host window. */
  sessionUrl: string | null | undefined;
  /** Backend policy flag (`PluginPageSession.allowSameOrigin`). */
  allowSameOrigin?: boolean;
  /** `window.location.origin` of the AI Toolbox window. */
  hostOrigin: string;
}

const OPAQUE_FRAME_ORIGIN_POLICY: PluginPageFrameOriginPolicy = {
  allowSameOrigin: false,
  eventOrigin: OPAQUE_EVENT_ORIGIN,
  targetOrigin: '*',
};

/**
 * Derive the iframe sandbox origin policy for a static/extension page.
 *
 * A page may only be framed with `allow-same-origin` when the backend policy
 * enables it AND `sessionUrl` resolves to an http(s) origin different from the
 * host window. The second check is a hard front-end guard: a same-origin
 * `allow-same-origin` frame would inherit the panel's origin, cookies and
 * `/_rpc` access, so it is never granted even if a misconfigured session asks
 * for it. Relative URLs resolve against the host origin and therefore stay
 * opaque (legacy `allow-scripts` sandbox, `'null'` event origin, `'*'` reply).
 */
export const resolvePluginPageFrameOriginPolicy = (
  input: PluginPageFrameOriginPolicyInput,
): PluginPageFrameOriginPolicy => {
  if (input.allowSameOrigin !== true) {
    return OPAQUE_FRAME_ORIGIN_POLICY;
  }
  const sessionUrl = input.sessionUrl?.trim();
  if (!sessionUrl) {
    return OPAQUE_FRAME_ORIGIN_POLICY;
  }
  let resolvedUrl: URL;
  try {
    resolvedUrl = new URL(sessionUrl, `${input.hostOrigin}/`);
  } catch {
    return OPAQUE_FRAME_ORIGIN_POLICY;
  }
  if (resolvedUrl.protocol !== 'http:' && resolvedUrl.protocol !== 'https:') {
    return OPAQUE_FRAME_ORIGIN_POLICY;
  }
  if (resolvedUrl.origin === input.hostOrigin) {
    return OPAQUE_FRAME_ORIGIN_POLICY;
  }
  return {
    allowSameOrigin: true,
    eventOrigin: resolvedUrl.origin,
    targetOrigin: resolvedUrl.origin,
  };
};

export interface EarlyServiceHelloGuardInput {
  /** Service URL from `PluginPageSession.serviceUrl`; `null` for static pages. */
  serviceUrl: string | null;
  /** Trusted service event origin (`loopback` origin or `"null"` for proxied); `null` when unusable. */
  expectedServiceOrigin: string | null;
  /** Service transport mode. Defaults to `'loopback'` for older callers. */
  serviceMode?: PluginPageServiceKind;
  /** `MessageEvent.origin` of the incoming message. */
  eventOrigin: string;
  /** True once the static entry page completed its nonce-bearing handshake. */
  entryHandshaken: boolean;
  /** True once the iframe handed over to the page's service UI. */
  inServiceMode: boolean;
  /** Per-document secret embedded in the entry URL fragment. */
  bridgeNonce: string;
  /** Bridge method of the incoming message. */
  method: string | undefined;
  /** `nonce` field of the incoming bridge message, if any. */
  messageNonce: unknown;
}

/**
 * Resolve the exact `MessageEvent.origin` a service document must carry.
 *
 * Proxied services stay in a `allow-scripts`-only iframe, so their origin is
 * always opaque (`"null"`); a real host or remote origin is rejected there.
 * Loopback services must match the validated loopback origin.
 */
const resolveExpectedServiceEventOrigin = (input: {
  expectedServiceOrigin: string | null;
  serviceMode?: PluginPageServiceKind;
}): string | null => {
  if (input.serviceMode === 'proxied') {
    return input.expectedServiceOrigin === OPAQUE_EVENT_ORIGIN
      ? OPAQUE_EVENT_ORIGIN
      : null;
  }
  return input.expectedServiceOrigin;
};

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
  const expectedEventOrigin = resolveExpectedServiceEventOrigin(input);
  if (!input.serviceUrl || !expectedEventOrigin || !input.bridgeNonce) {
    return false;
  }
  if (!input.entryHandshaken || input.inServiceMode) {
    return false;
  }
  if (input.method !== 'hello') {
    return false;
  }
  if (input.eventOrigin !== expectedEventOrigin) {
    return false;
  }
  return input.messageNonce === undefined || input.messageNonce === null;
};

export interface PluginPageMessageGuardInput {
  /** Service URL from `PluginPageSession.serviceUrl`; `null` for static pages. */
  serviceUrl: string | null;
  /** Trusted service event origin (`loopback` origin or `"null"` for proxied); `null` when unusable. */
  expectedServiceOrigin: string | null;
  /** Service transport mode. Defaults to `'loopback'` for older callers. */
  serviceMode?: PluginPageServiceKind;
  /**
   * Expected `MessageEvent.origin` of a static/extension entry document when
   * its policy grants an isolated `allow-same-origin` origin. `null`/absent
   * keeps the legacy opaque-origin nonce-only check.
   */
  expectedEntryOrigin?: string | null;
  /** `MessageEvent.origin` of the incoming message. */
  eventOrigin: string;
  /** True once the iframe handed over to the page's service UI. */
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
 * is the credential. When the page policy grants an isolated
 * `allow-same-origin` origin, the static entry must additionally come from that
 * exact `expectedEntryOrigin`. Once a service-capable page loads its own UI, every
 * message must come from exactly the expected service event origin (the
 * loopback origin, or `"null"` for a sandboxed proxied service); nonce-less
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
    const expectedEventOrigin = resolveExpectedServiceEventOrigin(input);
    if (!input.serviceUrl || !expectedEventOrigin) {
      return false;
    }
    if (input.eventOrigin !== expectedEventOrigin) {
      return false;
    }
    if (input.messageNonce === undefined || input.messageNonce === null) {
      return true;
    }
    return input.messageNonce === input.bridgeNonce;
  }
  const expectedEntryOrigin = input.expectedEntryOrigin ?? null;
  if (expectedEntryOrigin && input.eventOrigin !== expectedEntryOrigin) {
    return false;
  }
  return input.messageNonce === input.bridgeNonce;
};

export interface PluginPageServiceLoadHandshakeInput {
  /** True once the static entry page completed its nonce-bearing handshake. */
  entryHandshaken: boolean;
  /** True when `PluginPageSession.serviceUrl` resolved to a trusted target. */
  hasTrustedService: boolean;
}

/**
 * Whether the second (service) `onLoad` keeps the entry's handshake instead of
 * resetting it and starting another 10-second hello fuse.
 *
 * Some service UIs (e.g. `magpie-gptpool`) load `bridge.js` only on the entry
 * page and never send a second `hello` from their dashboard document. Once
 * the entry handshook and the service target is trusted, the handshake stays
 * valid across that navigation; service pages that do send `hello` are still
 * answered normally.
 */
export const shouldKeepHandshakeOnServiceLoad = (
  input: PluginPageServiceLoadHandshakeInput,
): boolean => input.entryHandshaken && input.hasTrustedService;

/**
 * AI Toolbox extension task and channel-quota methods belong to static entry
 * pages and extension tabs; a plugin's own service UI must not drive scheduled
 * tasks or the channel quota bridge.
 */
export const isPluginPageExtensionTaskBridgeAllowed = (inServiceMode: boolean): boolean =>
  !inServiceMode;

export const MAX_PLUGIN_PAGE_COPY_BYTES = 2 * 1024 * 1024;

export type PluginPageBridgeErrorCode = 'options_too_large';

export interface PluginPageBridgeErrorDescription {
  message: string;
  code?: PluginPageBridgeErrorCode;
}

const OPTIONS_TOO_LARGE_CODE: PluginPageBridgeErrorCode = 'options_too_large';
const OPTIONS_TOO_LARGE_PREFIX = `${OPTIONS_TOO_LARGE_CODE}:`;

/**
 * Turn a host error (Tauri rejects with strings; fetch/clipboard code may
 * throw `Error`) into the bridge's `{ error, code? }` fields. The backend
 * prefixes oversized options errors with `options_too_large:` so the page
 * learns the stable code even though Tauri commands only carry strings.
 */
export const describePluginPageBridgeError = (
  error: unknown,
  fallbackMessage: string,
): PluginPageBridgeErrorDescription => {
  let message = '';
  if (typeof error === 'string') {
    message = error;
  } else if (error instanceof Error) {
    message = error.message;
  } else if (
    error
    && typeof error === 'object'
    && typeof (error as { message?: unknown }).message === 'string'
  ) {
    message = (error as { message: string }).message;
  }
  const trimmed = message.trim();
  if (trimmed.startsWith(OPTIONS_TOO_LARGE_PREFIX) || trimmed === OPTIONS_TOO_LARGE_CODE) {
    const detail = trimmed
      .slice(OPTIONS_TOO_LARGE_CODE.length)
      .replace(/^:\s*/, '')
      .trim();
    return {
      message: detail || 'Plugin options can be at most 1 MiB of JSON',
      code: OPTIONS_TOO_LARGE_CODE,
    };
  }
  if (
    error
    && typeof error === 'object'
    && (error as { code?: unknown }).code === OPTIONS_TOO_LARGE_CODE
  ) {
    return {
      message: trimmed || 'Plugin options can be at most 1 MiB of JSON',
      code: OPTIONS_TOO_LARGE_CODE,
    };
  }
  return { message: trimmed || fallbackMessage };
};

export type PluginPageCopyTextResult =
  | { ok: true; text: string }
  | { ok: false; error: string };

/** Validate the `text.copy` payload: a string of at most 2 MiB of UTF-8. */
export const validatePluginPageCopyText = (value: unknown): PluginPageCopyTextResult => {
  if (typeof value !== 'string') {
    return { ok: false, error: 'text.copy requires a string' };
  }
  const byteLength = new TextEncoder().encode(value).length;
  if (byteLength > MAX_PLUGIN_PAGE_COPY_BYTES) {
    return { ok: false, error: 'text.copy text exceeds 2 MiB' };
  }
  return { ok: true, text: value };
};

export const MAX_PLUGIN_BRIDGE_EXTERNAL_URL_LENGTH = 2048;

/**
 * Validate a page's `url.open` target: an absolute `http:`/`https:` URL with a
 * hostname, no embedded credentials, of at most 2048 characters, and not on
 * the host window's own origin. Returns the normalized href, or `null`.
 */
export const validatePluginBridgeExternalUrl = (
  rawUrl: unknown,
  hostOrigin: string,
): string | null => {
  if (typeof rawUrl !== 'string') {
    return null;
  }
  const trimmed = rawUrl.trim();
  if (!trimmed || trimmed.length > MAX_PLUGIN_BRIDGE_EXTERNAL_URL_LENGTH) {
    return null;
  }
  let url: URL;
  try {
    url = new URL(trimmed);
  } catch {
    return null;
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') {
    return null;
  }
  if (!url.hostname) {
    return null;
  }
  if (url.username || url.password) {
    return null;
  }
  if (url.origin === hostOrigin) {
    return null;
  }
  return url.href;
};

export interface PluginPageBusySignalInput {
  event?: unknown;
  method?: unknown;
  data?: unknown;
  params?: unknown;
}

/**
 * Read a page's busy signal. Our bridge sends the nonce-bearing
 * `{ event: 'busy', data: { busy } }`; service UIs built on upstream
 * `pagebridge.js` send `{ method: 'busy', params: { busy } }`.
 */
export const readPluginPageBusySignal = (
  message: PluginPageBusySignalInput,
): boolean | null => {
  const readBusy = (value: unknown): boolean =>
    Boolean(
      value
      && typeof value === 'object'
      && (value as { busy?: unknown }).busy,
    );
  if (message.event === 'busy') {
    return readBusy(message.data);
  }
  if (message.method === 'busy') {
    return readBusy(message.params);
  }
  return null;
};
