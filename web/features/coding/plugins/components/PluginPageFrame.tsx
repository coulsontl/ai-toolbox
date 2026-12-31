import React from 'react';
import { Spin, Tooltip } from '@/ui';
import { ArrowLeft, RefreshCw, Settings2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  copyPluginPageImage,
  invokePluginPageFiles,
  invokePluginPageKv,
  openExternalUrl,
  readPluginPageBridge,
  savePluginPageImage,
  setPluginPageBridgeOptions,
  type PluginPageSession,
  type RegisteredPluginPage,
} from '@/services';
import { copyTextToClipboard } from '@/services/clipboardApi';
import { AppSwitch } from '@/components/common/AppSwitch';
import {
  isPluginBridgeRecord,
  readPluginBridgeImagePayload,
  requirePluginBridgeString,
} from '../utils/pluginBridge';
import {
  subscribeExtensionTaskStatusChanges,
  subscribeExtensionTaskTriggers,
} from '../utils/extensionTaskEvents';
import { handleExtensionTaskBridgeRequest } from '../utils/extensionTaskBridge';
import { handleExtensionChannelsBridgeRequest } from '../utils/extensionChannelsBridge';
import { handleExtensionGatewayBridgeRequest } from '../utils/extensionGatewayBridge';
import { handleExtensionNotifyBridgeRequest } from '../utils/extensionNotifyBridge';
import {
  describePluginPageBridgeError,
  isEarlyServiceHelloMessage,
  isPluginPageExtensionTaskBridgeAllowed,
  readPluginPageBusySignal,
  resolvePluginPageFrameOriginPolicy,
  resolvePluginPageLoadDecision,
  resolvePluginPageServiceTarget,
  shouldAcceptPluginPageBridgeMessage,
  shouldKeepHandshakeOnServiceLoad,
  validatePluginBridgeExternalUrl,
  validatePluginPageCopyText,
} from '../utils/pluginPageBridgeGuard';
import { formatPluginError, getPluginPageTitle } from '../utils/pluginFormatters';
import type { PluginBridgeTheme } from '../utils/pluginPageTheme';
import PluginPageGlyph from './PluginPageGlyph';
import styles from './PluginPageFrame.module.less';

const HELLO_TIMEOUT_MS = 10_000;
const URL_OPEN_COOLDOWN_MS = 500;

type PluginPageBridgeResponse =
  | { ok: true; result?: unknown }
  | { ok: false; error: string; code?: string };

interface BridgeError {
  kind: 'timeout' | 'page' | 'navigation';
  detail: string;
}

/** One `magpie.actions` dispatch waiting for this page's bridge handshake. */
export interface PluginPagePendingAction {
  seq: number;
  id: string;
  provider?: { id: string; name: string };
  agent?: { id: string; name: string };
}

interface PluginPageFrameProps {
  page: RegisteredPluginPage;
  session: PluginPageSession | null;
  sessionLoading: boolean;
  sessionError: string | null;
  visible: boolean;
  theme: PluginBridgeTheme;
  options: Record<string, unknown> | null;
  /** Whether this page currently owns a top-bar tab. */
  pinnedToTop: boolean;
  onTogglePinToTop: (checked: boolean) => void;
  /** Fill the top-bar tab without the plugin-center page top bar. */
  standalone?: boolean;
  /** Contextual back action shown at the left of the page top bar. */
  backAction?: { label: string; onBack: () => void } | null;
  /** A `magpie.actions` event to hand to this page once it is ready. */
  pendingAction?: PluginPagePendingAction | null;
  onRetrySession: () => void;
  onOptionsChanged: (pluginId: string, options: Record<string, unknown>) => void;
  onOpenOptions: (pluginId: string) => void;
  onOpenInstall: (packageName: string) => void;
  /** Confirms the latest queued action reached the page's bridge. */
  onActionDelivered?: (seq: number) => void;
  /** Whether the page reports itself busy (`magpie.busy`). */
  onBusyChange?: (busy: boolean) => void;
}

/**
 * One sandboxed plugin page. It owns the Magpie Bridge v1 endpoint of its
 * iframe; the page sees only this window, and every capability is forwarded to
 * a typed Tauri command. No request is answered without `hello` first.
 */
const PluginPageFrame: React.FC<PluginPageFrameProps> = ({
  page,
  session,
  sessionLoading,
  sessionError,
  visible,
  theme,
  options,
  pinnedToTop,
  onTogglePinToTop,
  standalone = false,
  backAction = null,
  pendingAction,
  onRetrySession,
  onOptionsChanged,
  onOpenOptions,
  onOpenInstall,
  onActionDelivered,
  onBusyChange,
}) => {
  const { t, i18n } = useTranslation();
  const title = getPluginPageTitle(page, i18n.language);
  const iframeRef = React.useRef<HTMLIFrameElement | null>(null);
  const helloTimerRef = React.useRef<number | null>(null);
  const handshakeRef = React.useRef(false);
  // Counts loads of the same iframe URL. A second load without a frame/session
  // change means the page navigated itself away from the trusted entry point.
  const loadCountRef = React.useRef(0);
  // True once a service-capable page handed the iframe over to its loopback
  // web UI. Only `session.serviceUrl` pages can enter this mode.
  const inServiceModeRef = React.useRef(false);
  // True once the static entry page completed its nonce-bearing handshake.
  // An early service `hello` is only trusted after that.
  const entryHandshakenRef = React.useRef(false);
  // A service page may answer `hello` before its own `load` event (slow
  // subresources). The following load must not reset that fresh handshake.
  const serviceHelloBeforeLoadRef = React.useRef(false);
  // The latest action seq this frame handed to the page; the same action must
  // not be dispatched twice when the prop object changes identity.
  const deliveredActionSeqRef = React.useRef(0);
  const deliveredTaskSeqRef = React.useRef(0);
  // Timestamp of the last accepted `url.open`; one frame opens one link per
  // cooldown window.
  const lastUrlOpenAtRef = React.useRef(0);
  const [frameKey, setFrameKey] = React.useState(0);
  // Bumped when a service page reloads so the handshake fuse starts again even
  // though `frameKey` / `sessionUrl` did not change.
  const [handshakeEpoch, setHandshakeEpoch] = React.useState(0);
  const [handshakeDone, setHandshakeDone] = React.useState(false);
  const [bridgeError, setBridgeError] = React.useState<BridgeError | null>(null);
  const [pageBusy, setPageBusy] = React.useState(false);
  const pageBusyRef = React.useRef(false);

  // The bridge listener is bound once per iframe, so everything it answers
  // reads from this latest-values ref instead of a stale closure.
  const liveRef = React.useRef({
    theme,
    options,
    visible,
    pendingAction,
    onOptionsChanged,
    onOpenInstall,
    onBusyChange,
  });
  React.useLayoutEffect(() => {
    liveRef.current = {
      theme,
      options,
      visible,
      pendingAction,
      onOptionsChanged,
      onOpenInstall,
      onBusyChange,
    };
  }, [onBusyChange, onOpenInstall, onOptionsChanged, options, pendingAction, theme, visible]);

  const updatePageBusy = React.useCallback((busy: boolean) => {
    if (pageBusyRef.current === busy) {
      return;
    }
    pageBusyRef.current = busy;
    setPageBusy(busy);
    liveRef.current.onBusyChange?.(busy);
  }, []);

  const resetPageBusy = React.useCallback(() => {
    if (!pageBusyRef.current) {
      return;
    }
    pageBusyRef.current = false;
    setPageBusy(false);
    liveRef.current.onBusyChange?.(false);
  }, []);

  const describeError = React.useCallback(
    (error: unknown) => formatPluginError(error),
    [],
  );

  const handleUrlOpen = React.useCallback(async (
    rawUrl: unknown,
  ): Promise<PluginPageBridgeResponse> => {
    if (!handshakeRef.current) {
      return { ok: false, error: 'hello required before bridge requests' };
    }
    if (!liveRef.current.visible || document.hidden) {
      return { ok: false, error: 'url.open is only allowed while the page is visible' };
    }
    const validUrl = validatePluginBridgeExternalUrl(rawUrl, window.location.origin);
    if (!validUrl) {
      return { ok: false, error: 'url.open requires an external http(s) URL' };
    }
    const now = Date.now();
    if (now - lastUrlOpenAtRef.current < URL_OPEN_COOLDOWN_MS) {
      return { ok: false, error: 'url.open is limited to one link at a time' };
    }
    lastUrlOpenAtRef.current = now;
    await openExternalUrl(validUrl);
    return { ok: true, result: { ok: true } };
  }, []);

  const sessionUrl = session?.url ?? null;

  // A loopback service UI is framed with `allow-same-origin`, so its messages
  // carry a real origin and the frame pins replies to that origin. A proxied
  // service (headless/Docker) runs on the panel's own host:port, so its iframe
  // stays `allow-scripts` only (opaque `"null"` origin, no panel cookies or
  // `/_rpc`); replies use `'*'` and rely on the `event.source` check.
  const serviceTarget = React.useMemo(
    () => resolvePluginPageServiceTarget(session?.serviceUrl, window.location.origin),
    [session?.serviceUrl],
  );

  // Static entry pages may opt into an isolated `allow-same-origin` origin.
  // The guard also verifies `session.url` is not same-origin with the host
  // window, so a misconfigured session can never grant panel-origin access.
  const frameOriginPolicy = React.useMemo(
    () => resolvePluginPageFrameOriginPolicy({
      sessionUrl,
      allowSameOrigin: session?.allowSameOrigin,
      hostOrigin: window.location.origin,
    }),
    [session?.allowSameOrigin, sessionUrl],
  );

  const getBridgeTargetOrigin = (): string => {
    if (inServiceModeRef.current && serviceTarget) {
      return serviceTarget.targetOrigin;
    }
    return frameOriginPolicy.targetOrigin;
  };

  // Per-frame secret passed in the iframe URL fragment; an external page that
  // self-navigates into this sandboxed iframe does not receive the fragment and
  // cannot spoof bridge messages even before `onLoad` fires.
  const bridgeNonce = React.useMemo(() => {
    if (!sessionUrl) {
      return '';
    }
    if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
      return crypto.randomUUID();
    }
    return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
  }, [frameKey, sessionUrl]);

  const frameSrc = React.useMemo(() => {
    if (!sessionUrl) {
      return null;
    }
    const separator = sessionUrl.includes('#') ? '&' : '#';
    return `${sessionUrl}${separator}_magpie_nonce=${encodeURIComponent(bridgeNonce)}`;
  }, [bridgeNonce, sessionUrl]);

  React.useLayoutEffect(() => {
    handshakeRef.current = false;
    inServiceModeRef.current = false;
    entryHandshakenRef.current = false;
    serviceHelloBeforeLoadRef.current = false;
    loadCountRef.current = 0;
    deliveredActionSeqRef.current = 0;
    lastUrlOpenAtRef.current = 0;
    setHandshakeDone(false);
    setBridgeError(null);
    resetPageBusy();
  }, [frameKey, resetPageBusy, sessionUrl]);

  React.useEffect(() => () => {
    if (pageBusyRef.current) {
      pageBusyRef.current = false;
      liveRef.current.onBusyChange?.(false);
    }
  }, []);

  const handleFrameLoad = React.useCallback(() => {
    loadCountRef.current += 1;
    const hasTrustedService = serviceTarget !== null;
    const decision = resolvePluginPageLoadDecision({
      serviceUrl: session?.serviceUrl ?? null,
      loadCount: loadCountRef.current,
      hasTrustedService,
    });
    if (decision === 'entry') {
      return;
    }
    if (decision === 'service' && serviceHelloBeforeLoadRef.current) {
      // The service document already said `hello` before its `load` event.
      // Keep that handshake; this load is only its late notification.
      serviceHelloBeforeLoadRef.current = false;
      return;
    }
    if (
      decision === 'service'
      && shouldKeepHandshakeOnServiceLoad({
        entryHandshaken: entryHandshakenRef.current,
        hasTrustedService,
      })
    ) {
      // The entry already handshook with the fragment nonce and the service
      // target is trusted. Some service UIs (e.g. magpie-gptpool) never send
      // a second `hello`; keep the handshake instead of starting another
      // 10-second fuse. Service UIs that do send `hello` are still answered.
      if (helloTimerRef.current !== null) {
        window.clearTimeout(helloTimerRef.current);
        helloTimerRef.current = null;
      }
      inServiceModeRef.current = true;
      handshakeRef.current = true;
      setHandshakeDone(true);
      setBridgeError(null);
      return;
    }
    // The previous document is gone either way; its handshake and fuse no
    // longer describe what is in the frame.
    if (helloTimerRef.current !== null) {
      window.clearTimeout(helloTimerRef.current);
      helloTimerRef.current = null;
    }
    handshakeRef.current = false;
    setHandshakeDone(false);
    if (decision === 'service') {
      // The static entry deliberately opened the plugin's own service UI
      // before it handshook. Wait for its fresh `hello` instead of treating
      // the load as a hijack; `seq` dedupe is intentionally kept so actions
      // already consumed by the entry page are not replayed.
      inServiceModeRef.current = true;
      setBridgeError(null);
      setHandshakeEpoch((current) => current + 1);
      return;
    }
    // The iframe navigated itself (link click, form submit, script redirect).
    // Its origin no longer matches the trusted plugin page, so stop talking to
    // it rather than expose host capabilities to whatever it loaded.
    resetPageBusy();
    setBridgeError({
      kind: 'navigation',
      detail: t('plugins.pageHost.navigationBlockedDetail'),
    });
  }, [resetPageBusy, serviceTarget, session?.serviceUrl, t]);

  // A page hidden from the reader has not had its chance to answer yet; the
  // ten-second fuse only runs while the page is actually shown.
  React.useEffect(() => {
    if (!sessionUrl || !visible || handshakeRef.current) {
      return undefined;
    }
    helloTimerRef.current = window.setTimeout(() => {
      setBridgeError({
        kind: 'timeout',
        detail: i18n.t('plugins.pageHost.timeoutDetail'),
      });
    }, HELLO_TIMEOUT_MS);
    return () => {
      if (helloTimerRef.current !== null) {
        window.clearTimeout(helloTimerRef.current);
        helloTimerRef.current = null;
      }
    };
  }, [frameKey, handshakeEpoch, i18n, sessionUrl, visible]);

  React.useEffect(() => {
    if (!session || !handshakeDone) {
      return;
    }
    iframeRef.current?.contentWindow?.postMessage(
      { magpie: 1, event: 'theme', data: theme },
      getBridgeTargetOrigin(),
    );
  }, [frameOriginPolicy, serviceTarget, handshakeDone, session, theme]);

  React.useEffect(() => {
    if (!session || !handshakeDone) {
      return;
    }
    iframeRef.current?.contentWindow?.postMessage(
      { magpie: 1, event: 'visibility', data: { visible } },
      getBridgeTargetOrigin(),
    );
  }, [frameOriginPolicy, serviceTarget, handshakeDone, session, visible]);

  // Hand one `magpie.actions` event to a page that has completed its
  // handshake. The bridge buffers it until the page registers `onAction`.
  React.useEffect(() => {
    if (!session || !handshakeDone || !pendingAction) {
      return;
    }
    if (deliveredActionSeqRef.current === pendingAction.seq) {
      return;
    }
    const frameWindow = iframeRef.current?.contentWindow;
    if (!frameWindow) {
      // The frame is between reloads (or unmounted by an error boundary); keep
      // the action queued so the next live handshake still receives it.
      return;
    }
    deliveredActionSeqRef.current = pendingAction.seq;
    frameWindow.postMessage(
      {
        magpie: 1,
        nonce: bridgeNonce,
        event: 'action',
        data: {
          id: pendingAction.id,
          ...(pendingAction.provider ? { provider: pendingAction.provider } : {}),
          ...(pendingAction.agent ? { agent: pendingAction.agent } : {}),
        },
      },
      getBridgeTargetOrigin(),
    );
    onActionDelivered?.(pendingAction.seq);
  }, [
    bridgeNonce,
    frameOriginPolicy,
    serviceTarget,
    handshakeDone,
    onActionDelivered,
    pendingAction,
    session,
  ]);

  // Scheduled-task triggers target one plugin tab/page. The page id is used as
  // the tab key so a page can register an event task without naming a tab.
  React.useEffect(() => {
    if (!session || !handshakeDone) {
      return undefined;
    }
    return subscribeExtensionTaskTriggers(page.pluginId, page.pageId, (payload) => {
      if (payload.seq <= deliveredTaskSeqRef.current) {
        return;
      }
      deliveredTaskSeqRef.current = payload.seq;
      iframeRef.current?.contentWindow?.postMessage(
        { magpie: 1, nonce: bridgeNonce, event: 'taskTrigger', data: payload },
        getBridgeTargetOrigin(),
      );
    });
  }, [bridgeNonce, frameOriginPolicy, serviceTarget, handshakeDone, page.pageId, page.pluginId, session]);

  React.useEffect(() => {
    if (!session || !handshakeDone) {
      return undefined;
    }
    return subscribeExtensionTaskStatusChanges(page.pluginId, (payload) => {
      iframeRef.current?.contentWindow?.postMessage(
        { magpie: 1, nonce: bridgeNonce, event: 'taskStatusChange', data: payload },
        getBridgeTargetOrigin(),
      );
    });
  }, [bridgeNonce, frameOriginPolicy, serviceTarget, handshakeDone, page.pluginId, session]);

  // Attach before the parent paints: an iframe served from the local page
  // server can start talking as soon as it is in the DOM.
  React.useLayoutEffect(() => {
    if (!session) {
      return undefined;
    }

    const handleMessage = (event: MessageEvent) => {
      const iframe = iframeRef.current;
      if (!iframe || event.source !== iframe.contentWindow) {
        return;
      }
      const message = event.data as {
        magpie?: number;
        nonce?: string;
        id?: number | string;
        method?: string;
        params?: Record<string, unknown>;
        event?: string;
        data?: unknown;
        error?: string;
        code?: string;
      } | null;
      if (!message || message.magpie !== 1) {
        return;
      }
      // A service-mode frame belongs to exactly one origin (`"null"` for a
      // sandboxed proxied service, the loopback origin otherwise). Any other
      // document that replaced it (a different loopback port, a remote site,
      // or the real host origin in proxied mode) is an unsanctioned
      // navigation: drop the bridge and unmount the frame immediately.
      if (inServiceModeRef.current && event.origin !== serviceTarget?.eventOrigin) {
        if (helloTimerRef.current !== null) {
          window.clearTimeout(helloTimerRef.current);
          helloTimerRef.current = null;
        }
        handshakeRef.current = false;
        setHandshakeDone(false);
        resetPageBusy();
        setBridgeError({
          kind: 'navigation',
          detail: t('plugins.pageHost.navigationBlockedDetail'),
        });
        return;
      }
      // A panel reports its content height; a full page frame fills its view,
      // so `size` is acknowledged and ignored rather than treated as a request.
      if (message.method === 'size') {
        return;
      }
      if (isEarlyServiceHelloMessage({
        serviceUrl: session.serviceUrl ?? null,
        expectedServiceOrigin: serviceTarget?.eventOrigin ?? null,
        serviceMode: serviceTarget?.kind,
        eventOrigin: event.origin,
        entryHandshaken: entryHandshakenRef.current,
        inServiceMode: inServiceModeRef.current,
        bridgeNonce,
        method: message.method,
        messageNonce: message.nonce,
      })) {
        // Adopt service mode now so this document's only `hello` is answered;
        // the matching `onLoad` arrives later and keeps the handshake.
        inServiceModeRef.current = true;
        serviceHelloBeforeLoadRef.current = true;
      }
      if (!shouldAcceptPluginPageBridgeMessage({
        serviceUrl: session.serviceUrl ?? null,
        expectedServiceOrigin: serviceTarget?.eventOrigin ?? null,
        serviceMode: serviceTarget?.kind,
        expectedEntryOrigin: frameOriginPolicy.allowSameOrigin
          ? frameOriginPolicy.eventOrigin
          : null,
        eventOrigin: event.origin,
        inServiceMode: inServiceModeRef.current,
        bridgeNonce,
        messageNonce: message.nonce,
      })) {
        return;
      }

      const busySignal = readPluginPageBusySignal(message);
      if (busySignal !== null) {
        updatePageBusy(busySignal);
        return;
      }

      if (message.method === 'error') {
        if (helloTimerRef.current !== null) {
          window.clearTimeout(helloTimerRef.current);
          helloTimerRef.current = null;
        }
        resetPageBusy();
        setBridgeError({
          kind: 'page',
          detail: String(message.params?.message ?? t('plugins.pageHost.errorFallback')),
        });
        return;
      }

      const method = message.method;
      if (!method) {
        return;
      }
      const requestId = message.id;
      const hasRequestId = requestId !== undefined && requestId !== null;
      // Upstream service UIs may send `url.open` without a request id, so
      // accept it both with and without one.
      if (!hasRequestId && method !== 'url.open') {
        return;
      }

      const respond = (payload: PluginPageBridgeResponse) => {
        if (!hasRequestId) {
          return;
        }
        iframe.contentWindow?.postMessage(
          { magpie: 1, id: requestId, ...payload },
          getBridgeTargetOrigin(),
        );
      };

      const handleRequest = async (): Promise<PluginPageBridgeResponse> => {
        const params = message.params ?? {};
        if (method !== 'hello' && !handshakeRef.current) {
          return { ok: false, error: 'hello required before bridge requests' };
        }
        switch (method) {
          case 'hello': {
            if (helloTimerRef.current !== null) {
              window.clearTimeout(helloTimerRef.current);
              helloTimerRef.current = null;
            }
            handshakeRef.current = true;
            if (!inServiceModeRef.current) {
              entryHandshakenRef.current = true;
            }
            setHandshakeDone(true);
            setBridgeError((current) => (current?.kind === 'timeout' ? null : current));
            const current = liveRef.current;
            return {
              ok: true,
              result: {
                dark: current.theme.dark,
                lang: current.theme.lang,
                tokens: current.theme.tokens,
                wall: current.theme.wall,
                context: {
                  pluginId: page.pluginId,
                  pageId: page.pageId,
                  ...(current.pendingAction?.provider
                    ? { provider: current.pendingAction.provider }
                    : {}),
                },
                service: session.serviceUrl ?? null,
                visible: current.visible,
              },
            };
          }
          case 'options.get':
            return { ok: true, result: liveRef.current.options ?? {} };
          case 'options.set': {
            const nextOptions = isPluginBridgeRecord(params.options) ? params.options : params;
            try {
              const stored = await setPluginPageBridgeOptions(
                page.pluginId,
                nextOptions,
              );
              liveRef.current = { ...liveRef.current, options: stored };
              liveRef.current.onOptionsChanged(page.pluginId, stored);
              return { ok: true, result: stored };
            } catch (error) {
              const described = describePluginPageBridgeError(error, describeError(error));
              return {
                ok: false,
                error: described.message,
                ...(described.code ? { code: described.code } : {}),
              };
            }
          }
          case 'read': {
            const scope = typeof params.scope === 'string'
              ? params.scope
              : typeof params.name === 'string'
                ? params.name
                : '';
            if (!scope) {
              return { ok: false, error: 'read requires a scope' };
            }
            const result = await readPluginPageBridge(
              page.pluginId,
              scope,
              isPluginBridgeRecord(params.params) ? params.params : {},
            );
            return { ok: true, result };
          }
          case 'storage.get': {
            const key = requirePluginBridgeString(params.key);
            if (!key) {
              return { ok: false, error: 'storage.get requires a non-empty key' };
            }
            const result = await invokePluginPageKv({
              pluginId: page.pluginId,
              op: 'get',
              key,
            });
            return { ok: true, result: result ?? null };
          }
          case 'storage.set': {
            const key = requirePluginBridgeString(params.key);
            if (!key) {
              return { ok: false, error: 'storage.set requires a non-empty key' };
            }
            if (!Object.prototype.hasOwnProperty.call(params, 'value')) {
              return { ok: false, error: 'storage.set requires a value' };
            }
            await invokePluginPageKv({
              pluginId: page.pluginId,
              op: 'set',
              key,
              value: params.value,
            });
            return { ok: true, result: { ok: true } };
          }
          case 'storage.delete': {
            const key = requirePluginBridgeString(params.key);
            if (!key) {
              return { ok: false, error: 'storage.delete requires a non-empty key' };
            }
            const result = await invokePluginPageKv({
              pluginId: page.pluginId,
              op: 'delete',
              key,
            });
            return { ok: true, result };
          }
          case 'storage.list': {
            if (params.prefix !== undefined && typeof params.prefix !== 'string') {
              return { ok: false, error: 'storage.list prefix must be a string' };
            }
            const result = await invokePluginPageKv({
              pluginId: page.pluginId,
              op: 'list',
              prefix: typeof params.prefix === 'string' ? params.prefix : undefined,
            });
            return { ok: true, result };
          }
          case 'storage.clear': {
            await invokePluginPageKv({ pluginId: page.pluginId, op: 'clear' });
            return { ok: true, result: { ok: true } };
          }
          case 'files.readText': {
            const path = requirePluginBridgeString(params.path);
            if (!path) {
              return { ok: false, error: 'files.readText requires a non-empty path' };
            }
            const result = await invokePluginPageFiles({
              pluginId: page.pluginId,
              op: 'readText',
              path,
            });
            return { ok: true, result };
          }
          case 'files.writeText': {
            const path = requirePluginBridgeString(params.path);
            if (!path) {
              return { ok: false, error: 'files.writeText requires a non-empty path' };
            }
            if (typeof params.content !== 'string') {
              return { ok: false, error: 'files.writeText requires string content' };
            }
            const result = await invokePluginPageFiles({
              pluginId: page.pluginId,
              op: 'writeText',
              path,
              content: params.content,
            });
            return { ok: true, result };
          }
          case 'files.readBytes': {
            const path = requirePluginBridgeString(params.path);
            if (!path) {
              return { ok: false, error: 'files.readBytes requires a non-empty path' };
            }
            const result = await invokePluginPageFiles({
              pluginId: page.pluginId,
              op: 'readBytes',
              path,
            });
            return { ok: true, result };
          }
          case 'files.writeBytes': {
            const path = requirePluginBridgeString(params.path);
            if (!path) {
              return { ok: false, error: 'files.writeBytes requires a non-empty path' };
            }
            const content = params.content ?? params.base64;
            if (typeof content !== 'string') {
              return { ok: false, error: 'files.writeBytes requires base64 content' };
            }
            const result = await invokePluginPageFiles({
              pluginId: page.pluginId,
              op: 'writeBytes',
              path,
              content,
            });
            return { ok: true, result };
          }
          case 'files.list': {
            const path = requirePluginBridgeString(params.path);
            if (!path) {
              return { ok: false, error: 'files.list requires a non-empty path' };
            }
            const result = await invokePluginPageFiles({
              pluginId: page.pluginId,
              op: 'list',
              path,
            });
            return { ok: true, result };
          }
          case 'files.stat': {
            const path = requirePluginBridgeString(params.path);
            if (!path) {
              return { ok: false, error: 'files.stat requires a non-empty path' };
            }
            const result = await invokePluginPageFiles({
              pluginId: page.pluginId,
              op: 'stat',
              path,
            });
            return { ok: true, result };
          }
          case 'files.delete': {
            const path = requirePluginBridgeString(params.path);
            if (!path) {
              return { ok: false, error: 'files.delete requires a non-empty path' };
            }
            const result = await invokePluginPageFiles({
              pluginId: page.pluginId,
              op: 'delete',
              path,
            });
            return { ok: true, result };
          }
          case 'text.copy': {
            const validated = validatePluginPageCopyText(params.text);
            if (!validated.ok) {
              return { ok: false, error: validated.error };
            }
            try {
              await copyTextToClipboard(validated.text);
            } catch (error) {
              const detail = error instanceof Error && error.message
                ? `: ${error.message}`
                : '';
              return { ok: false, error: `Could not write to the clipboard${detail}` };
            }
            return { ok: true, result: { ok: true } };
          }
          case 'image.copy': {
            const data = await readPluginBridgeImagePayload(params.data ?? params.png);
            if (!data) {
              return { ok: false, error: 'image.copy requires base64 data or a Blob' };
            }
            await copyPluginPageImage(data);
            return { ok: true, result: true };
          }
          case 'image.save': {
            const data = await readPluginBridgeImagePayload(params.data ?? params.png);
            if (!data) {
              return { ok: false, error: 'image.save requires base64 data or a Blob' };
            }
            const filename = typeof params.filename === 'string'
              ? params.filename
              : typeof params.name === 'string'
                ? params.name
                : undefined;
            const path = await savePluginPageImage(data, filename);
            return { ok: true, result: { path } };
          }
          case 'plugin.open': {
            const packageName = typeof params.name === 'string'
              ? params.name
              : typeof params.package === 'string'
                ? params.package
                : '';
            if (!packageName) {
              return { ok: false, error: 'plugin.open requires a package name' };
            }
            liveRef.current.onOpenInstall(packageName);
            return { ok: true, result: true };
          }
          case 'url.open':
            return handleUrlOpen(params.url);
          default: {
            if (!isPluginPageExtensionTaskBridgeAllowed(inServiceModeRef.current)) {
              return { ok: false, error: `unknown bridge method: ${method}` };
            }
            const taskResponse = await handleExtensionTaskBridgeRequest(
              page.pluginId,
              method,
              params,
              { tabId: page.pageId },
            );
            if (taskResponse) {
              return taskResponse;
            }
            const channelsResponse = await handleExtensionChannelsBridgeRequest(
              page.pluginId,
              method,
              params,
            );
            if (channelsResponse) {
              return channelsResponse;
            }
            const gatewayResponse = await handleExtensionGatewayBridgeRequest(
              page.pluginId,
              method,
              params,
            );
            if (gatewayResponse) {
              return gatewayResponse;
            }
            const notifyResponse = await handleExtensionNotifyBridgeRequest(
              page.pluginId,
              method,
              params,
            );
            if (notifyResponse) {
              return notifyResponse;
            }
            return { ok: false, error: `unknown bridge method: ${method}` };
          }
        }
      };

      void handleRequest().then(respond).catch((error) => {
        respond({ ok: false, error: describeError(error) });
      });
    };

    window.addEventListener('message', handleMessage);
    return () => window.removeEventListener('message', handleMessage);
  }, [
    bridgeNonce,
    describeError,
    frameOriginPolicy,
    handleUrlOpen,
    serviceTarget,
    page.pageId,
    page.pluginId,
    resetPageBusy,
    session,
    t,
    updatePageBusy,
  ]);

  const handleReload = () => {
    handshakeRef.current = false;
    inServiceModeRef.current = false;
    entryHandshakenRef.current = false;
    serviceHelloBeforeLoadRef.current = false;
    loadCountRef.current = 0;
    setBridgeError(null);
    setHandshakeDone(false);
    // The backend revokes a service page's token when its options or the Bun
    // host change; ask for a fresh session, then still bump the key so the
    // frame reloads even if the URL comes back unchanged.
    if (page.servicePort || session?.serviceUrl) {
      onRetrySession();
    }
    setFrameKey((current) => current + 1);
  };

  const handleRetry = () => {
    if (sessionError) {
      onRetrySession();
      return;
    }
    handleReload();
  };

  const errorTitle = sessionError
    ? t('plugins.pageHost.openFailed')
    : bridgeError?.kind === 'timeout'
      ? t('plugins.pageHost.unresponsiveTitle')
      : bridgeError?.kind === 'navigation'
        ? t('plugins.pageHost.navigationBlockedTitle')
        : t('plugins.pageHost.errorTitle');
  const errorDetail = sessionError
    ?? bridgeError?.detail
    ?? '';

  const showFrame = Boolean(session) && !sessionError && !bridgeError;
  const showLoading = sessionLoading && !sessionError && !bridgeError;

  return (
    <div
      className={`${styles.frame} ${standalone ? styles.frameStandalone : ''}`}
      style={{ display: visible ? 'flex' : 'none' }}
    >
      {standalone ? null : (
        <header className={styles.topbar}>
          {backAction ? (
            <>
              <Tooltip title={backAction.label}>
                <button
                  type="button"
                  className={`${styles.toolButton} ${styles.backButton}`}
                  aria-label={backAction.label}
                  onClick={backAction.onBack}
                >
                  <ArrowLeft size={14} aria-hidden="true" />
                  <span className={styles.toolLabel}>{backAction.label}</span>
                </button>
              </Tooltip>
              <span className={styles.actionsDivider} aria-hidden="true" />
            </>
          ) : null}
          <PluginPageGlyph
            iconDataUrl={page.iconDataUrl}
            pluginIcon={page.pluginIcon}
            pluginName={page.pluginName || page.packageName}
            title={title}
            size={24}
          />
          <div className={styles.heading}>
            <span className={styles.title} title={title}>{title}</span>
            <span className={styles.meta}>
              <span className={styles.pluginName} title={page.pluginName || page.packageName}>
                {page.pluginName || page.packageName}
              </span>
              {page.pluginVersion ? (
                <span className={styles.version}>v{page.pluginVersion}</span>
              ) : null}
            </span>
          </div>
          {pageBusy ? (
            <span
              className={styles.busyStatus}
              role="status"
              aria-label={t('plugins.tasks.status.running')}
              title={t('plugins.tasks.status.running')}
            >
              <span className={styles.busyDot} aria-hidden="true" />
            </span>
          ) : null}
          <div className={styles.actions}>
            <Tooltip title={t('plugins.pageHost.showInTopBarTooltip')}>
              <label className={styles.pinToggle}>
                <AppSwitch
                  size="sm"
                  checked={pinnedToTop}
                  onChange={onTogglePinToTop}
                  ariaLabel={t('plugins.pageHost.showInTopBar')}
                />
                <span className={styles.pinToggleLabel}>
                  {t('plugins.pageHost.showInTopBar')}
                </span>
              </label>
            </Tooltip>
            <span className={styles.actionsDivider} aria-hidden="true" />
            <button
              type="button"
              className={styles.toolButton}
              aria-label={t('plugins.pageHost.reload')}
              onClick={handleReload}
            >
              <RefreshCw size={14} aria-hidden="true" />
              <span className={styles.toolLabel}>{t('plugins.pageHost.reload')}</span>
            </button>
            <button
              type="button"
              className={styles.toolButton}
              aria-label={t('plugins.pageHost.options')}
              onClick={() => onOpenOptions(page.pluginId)}
            >
              <Settings2 size={14} aria-hidden="true" />
              <span className={styles.toolLabel}>{t('plugins.pageHost.options')}</span>
            </button>
          </div>
        </header>
      )}

      <div className={styles.body}>
        {showFrame && session && frameSrc ? (
          // Loopback service pages need their real origin for `event.origin`
          // binding. Proxied service pages run on the panel's own host:port,
          // so they must stay `allow-scripts` only (opaque origin, no panel
          // cookies or `/_rpc`); the static entry is forced opaque too.
          <iframe
            key={frameKey}
            ref={iframeRef}
            className={styles.iframe}
            src={frameSrc}
            title={title}
            sandbox={serviceTarget?.kind === 'loopback' || frameOriginPolicy.allowSameOrigin
              ? 'allow-scripts allow-same-origin'
              : 'allow-scripts'}
            referrerPolicy="no-referrer"
            onLoad={handleFrameLoad}
          />
        ) : null}
        {showLoading ? (
          <div className={styles.placeholder}>
            <Spin size="small" />
            <span>{t('plugins.pageHost.loading')}</span>
          </div>
        ) : null}
        {!sessionLoading && !showFrame ? (
          <div className={styles.placeholder} role="alert">
            <span className={styles.errorTitle}>{errorTitle}</span>
            <p className={styles.errorDetail}>{errorDetail}</p>
            <button type="button" className={styles.retryButton} onClick={handleRetry}>
              <RefreshCw size={14} aria-hidden="true" />
              <span>
                {bridgeError?.kind === 'navigation'
                  ? t('plugins.pageHost.reload')
                  : t('plugins.pageHost.retry')}
              </span>
            </button>
          </div>
        ) : null}
      </div>
    </div>
  );
};

export default PluginPageFrame;
