import React from 'react';
import { Spin } from '@/ui';
import { RefreshCw } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import {
  closePluginGatewayWidget,
  closePluginPanel,
  copyPluginPageImage,
  invokePluginPageFiles,
  invokePluginPageKv,
  openPluginGatewayWidget,
  openPluginPanel,
  readPluginPageBridge,
  savePluginPageImage,
  setPluginPageBridgeOptions,
  type PluginPageSession,
} from '@/services';
import {
  isPluginBridgeRecord,
  readPluginBridgeImagePayload,
  requirePluginBridgeString,
  type PluginBridgeResponse,
} from '../../plugins/utils/pluginBridge';
import { handleExtensionChannelsBridgeRequest } from '../../plugins/utils/extensionChannelsBridge';
import { handleExtensionGatewayBridgeRequest } from '../../plugins/utils/extensionGatewayBridge';
import { handleExtensionNotifyBridgeRequest } from '../../plugins/utils/extensionNotifyBridge';
import { resolvePluginPageFrameOriginPolicy } from '../../plugins/utils/pluginPageBridgeGuard';
import { formatPluginError } from '../../plugins/utils/pluginFormatters';
import { usePluginBridgeTheme } from '../../plugins/utils/pluginPageTheme';
import styles from './GatewayPluginWidgetFrame.module.less';

const DEFAULT_WIDGET_HEIGHT = 220;
const MIN_WIDGET_HEIGHT = 80;
const MAX_WIDGET_HEIGHT = 960;
const MIN_UNAVAILABLE_HEIGHT = 140;
const HELLO_TIMEOUT_MS = 10_000;

interface WidgetBridgeError {
  kind: 'timeout' | 'page' | 'navigation';
  detail: string;
}

interface WidgetBridgeMessage {
  magpie?: number;
  nonce?: string;
  id?: number | string;
  method?: string;
  params?: Record<string, unknown>;
  event?: string;
  data?: { height?: unknown } | null;
}

/** Live gateway filter state forwarded to a mounted plugin widget. */
export interface GatewayWidgetFilterState {
  cliKey: string | null;
  preset: string;
  startDate: number;
  endDate: number;
  refreshSeq: number;
}

export interface GatewayPluginWidgetFrameProps {
  pluginId: string;
  widgetId: string;
  kind: 'plugin_widget' | 'plugin_panel';
  title: string;
  pluginName?: string;
  defaultHeight?: number;
  height?: number | null;
  active?: boolean;
  gatewayFilter: GatewayWidgetFilterState;
  headerActions?: React.ReactNode;
  unavailable?: boolean;
  onReplace?: () => void;
  onRemove?: () => void;
  onOptionsChanged?: (pluginId: string, options: Record<string, unknown>) => void;
  onOpenInstall?: (packageName: string) => void;
}

// One host token exists per widget key; opening replaces it. A stale close from
// an earlier mount (layout change, React StrictMode) must not revoke the token a
// newer mount just opened, so each mount claims a generation.
const widgetSessionGenerations = new Map<string, number>();

const clampWidgetHeight = (value: number): number =>
  Math.min(MAX_WIDGET_HEIGHT, Math.max(MIN_WIDGET_HEIGHT, Math.round(value)));

const resolvePreferredHeight = (
  height?: number | null,
  defaultHeight?: number,
): number => {
  const candidate = height ?? defaultHeight;
  if (typeof candidate !== 'number' || !Number.isFinite(candidate)) {
    return DEFAULT_WIDGET_HEIGHT;
  }
  return clampWidgetHeight(candidate);
};

const UNAVAILABLE_OPEN_ERROR_PATTERN =
  /(?:disabled|not installed|no\s+(?:gateway\s+)?widget|no\s+panel|widget[^\n]*not\s+found|panel[^\n]*not\s+found|plugin[^\n]*not\s+found)/i;

const isUnavailableOpenError = (message: string): boolean =>
  UNAVAILABLE_OPEN_ERROR_PATTERN.test(message);

interface WidgetHeaderProps {
  title: string;
  pluginName?: string;
  headerActions?: React.ReactNode;
}

const WidgetHeader: React.FC<WidgetHeaderProps> = ({
  title,
  pluginName,
  headerActions,
}) => (
  <div className={styles.header}>
    <div className={styles.heading}>
      <span className={styles.title} title={title}>{title}</span>
      {pluginName ? (
        <span className={styles.pluginName} title={pluginName}>{pluginName}</span>
      ) : null}
    </div>
    {headerActions ? <div className={styles.actions}>{headerActions}</div> : null}
  </div>
);

interface WidgetErrorBoundaryProps {
  widgetKey: string;
  title: string;
  pluginName?: string;
  headerActions?: React.ReactNode;
  fallbackHeight: number;
  fallbackTitle: string;
  retryLabel: string;
  children: React.ReactNode;
}

interface WidgetErrorBoundaryState {
  error: Error | null;
}

class GatewayPluginWidgetErrorBoundary extends React.Component<
  WidgetErrorBoundaryProps,
  WidgetErrorBoundaryState
> {
  state: WidgetErrorBoundaryState = { error: null };

  static getDerivedStateFromError(error: unknown): WidgetErrorBoundaryState {
    return {
      error: error instanceof Error ? error : new Error(String(error)),
    };
  }

  componentDidUpdate(previousProps: WidgetErrorBoundaryProps) {
    if (this.state.error && previousProps.widgetKey !== this.props.widgetKey) {
      this.setState({ error: null });
    }
  }

  render() {
    if (!this.state.error) {
      return this.props.children;
    }
    return (
      <div className={styles.widget}>
        <WidgetHeader
          title={this.props.title}
          pluginName={this.props.pluginName}
          headerActions={this.props.headerActions}
        />
        <div
          className={styles.body}
          style={{ height: Math.max(this.props.fallbackHeight, DEFAULT_WIDGET_HEIGHT) }}
        >
          <div className={styles.placeholder} role="alert">
            <span className={styles.errorTitle}>{this.props.fallbackTitle}</span>
            <span className={styles.placeholderDetail}>
              {this.state.error.message || String(this.state.error)}
            </span>
            <div className={styles.actionsRow}>
              <button
                type="button"
                className={styles.actionButton}
                onClick={() => this.setState({ error: null })}
              >
                <RefreshCw size={13} aria-hidden="true" />
                <span>{this.props.retryLabel}</span>
              </button>
            </div>
          </div>
        </div>
      </div>
    );
  }
}

const GatewayPluginWidgetFrameInner: React.FC<GatewayPluginWidgetFrameProps> = ({
  pluginId,
  widgetId,
  kind,
  title,
  pluginName,
  defaultHeight,
  height,
  active,
  gatewayFilter,
  headerActions,
  unavailable = false,
  onReplace,
  onRemove,
  onOptionsChanged,
  onOpenInstall,
}) => {
  const { t, i18n } = useTranslation();
  const theme = usePluginBridgeTheme();
  const isActive = active !== false;
  const iframeRef = React.useRef<HTMLIFrameElement | null>(null);
  const helloTimerRef = React.useRef<number | null>(null);
  const handshakeRef = React.useRef(false);
  const loadCountRef = React.useRef(0);
  const optionsRef = React.useRef<Record<string, unknown> | null>(null);
  const lastFilterKeyRef = React.useRef<string | null>(null);
  const myGenerationRef = React.useRef<number | null>(null);
  const [frameKey, setFrameKey] = React.useState(0);
  const [session, setSession] = React.useState<PluginPageSession | null>(null);
  const [loading, setLoading] = React.useState(!unavailable);
  const [openError, setOpenError] = React.useState<string | null>(null);
  const [bridgeError, setBridgeError] = React.useState<WidgetBridgeError | null>(null);
  const [handshakeDone, setHandshakeDone] = React.useState(false);
  const preferredHeight = resolvePreferredHeight(height, defaultHeight);
  const preferredHeightRef = React.useRef(preferredHeight);
  preferredHeightRef.current = preferredHeight;
  const [frameHeight, setFrameHeight] = React.useState(preferredHeight);

  // The bridge listener is bound once per session, so latest props live in a ref.
  const liveRef = React.useRef({
    theme,
    active: isActive,
    onOptionsChanged,
    onOpenInstall,
  });
  React.useLayoutEffect(() => {
    liveRef.current = {
      theme,
      active: isActive,
      onOptionsChanged,
      onOpenInstall,
    };
  }, [isActive, onOpenInstall, onOptionsChanged, theme]);

  React.useEffect(() => {
    setFrameHeight(preferredHeight);
  }, [preferredHeight]);

  React.useEffect(() => {
    if (unavailable) {
      myGenerationRef.current = null;
      setLoading(false);
      setSession(null);
      setOpenError(null);
      setBridgeError(null);
      setHandshakeDone(false);
      setFrameHeight(preferredHeightRef.current);
      handshakeRef.current = false;
      loadCountRef.current = 0;
      return undefined;
    }

    let disposed = false;
    const sessionKey = `${kind}:${pluginId}:${widgetId}`;
    const generation = (widgetSessionGenerations.get(sessionKey) ?? 0) + 1;
    widgetSessionGenerations.set(sessionKey, generation);
    myGenerationRef.current = generation;
    setLoading(true);
    setOpenError(null);
    setSession(null);
    setBridgeError(null);
    setHandshakeDone(false);
    setFrameHeight(preferredHeightRef.current);
    handshakeRef.current = false;
    loadCountRef.current = 0;
    optionsRef.current = null;

    const opening = kind === 'plugin_panel'
      ? openPluginPanel(pluginId, widgetId)
      : openPluginGatewayWidget(pluginId, widgetId);
    opening.then((nextSession) => {
      if (disposed) {
        return;
      }
      optionsRef.current = isPluginBridgeRecord(nextSession.options)
        ? nextSession.options
        : {};
      setSession(nextSession);
      setLoading(false);
    }).catch((openFailure) => {
      if (disposed) {
        return;
      }
      setOpenError(formatPluginError(openFailure));
      setLoading(false);
    });

    return () => {
      disposed = true;
      // Close only after a pending open settles, so the host token cannot be
      // created by a late answer after the cleanup already ran. Skip it when a
      // newer mount has already replaced this widget's token.
      void opening
        .then(() => {
          if (widgetSessionGenerations.get(sessionKey) !== generation) {
            return undefined;
          }
          return kind === 'plugin_panel'
            ? closePluginPanel(pluginId, widgetId)
            : closePluginGatewayWidget(pluginId, widgetId);
        })
        .catch(() => undefined);
    };
  }, [frameKey, kind, pluginId, unavailable, widgetId]);

  const sessionUrl = session?.url ?? null;

  // Static widget pages may opt into an isolated `allow-same-origin` origin.
  // The guard also rejects same-origin `session.url`, so the frame never gains
  // panel-origin access.
  const frameOriginPolicy = React.useMemo(
    () => resolvePluginPageFrameOriginPolicy({
      sessionUrl,
      allowSameOrigin: session?.allowSameOrigin,
      hostOrigin: window.location.origin,
    }),
    [session?.allowSameOrigin, sessionUrl],
  );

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
    loadCountRef.current = 0;
    lastFilterKeyRef.current = null;
    setHandshakeDone(false);
    setBridgeError(null);
  }, [frameKey, sessionUrl]);

  /** Release the host token this mount opened, unless a newer mount owns it. */
  const closeOwnSession = React.useCallback(() => {
    const generation = myGenerationRef.current;
    if (generation === null) {
      return;
    }
    const sessionKey = `${kind}:${pluginId}:${widgetId}`;
    if (widgetSessionGenerations.get(sessionKey) !== generation) {
      return;
    }
    void (kind === 'plugin_panel'
      ? closePluginPanel(pluginId, widgetId)
      : closePluginGatewayWidget(pluginId, widgetId)
    ).catch(() => undefined);
  }, [kind, pluginId, widgetId]);

  const handleFrameLoad = React.useCallback(() => {
    loadCountRef.current += 1;
    if (loadCountRef.current <= 1) {
      return;
    }
    // The iframe navigated itself (link click, form submit, script redirect).
    // Its origin no longer matches the trusted plugin entry point, so stop
    // talking to it rather than expose host capabilities to whatever loaded.
    if (helloTimerRef.current !== null) {
      window.clearTimeout(helloTimerRef.current);
      helloTimerRef.current = null;
    }
    handshakeRef.current = false;
    setHandshakeDone(false);
    closeOwnSession();
    setBridgeError({
      kind: 'navigation',
      detail: t('plugins.pageHost.navigationBlockedDetail'),
    });
  }, [closeOwnSession, t]);

  // A widget the reader cannot see has not had its chance to answer yet; the
  // ten-second fuse only runs while the widget is actually shown.
  React.useEffect(() => {
    if (!sessionUrl || !isActive || handshakeRef.current) {
      return undefined;
    }
    helloTimerRef.current = window.setTimeout(() => {
      helloTimerRef.current = null;
      closeOwnSession();
      setBridgeError({
        kind: 'timeout',
        detail: i18n.t('gateway.page.statistics.dashboard.pluginWidget.handshakeTimeout'),
      });
    }, HELLO_TIMEOUT_MS);
    return () => {
      if (helloTimerRef.current !== null) {
        window.clearTimeout(helloTimerRef.current);
        helloTimerRef.current = null;
      }
    };
  }, [closeOwnSession, frameKey, i18n, isActive, sessionUrl]);

  React.useEffect(() => {
    if (!session || !handshakeDone) {
      return;
    }
    iframeRef.current?.contentWindow?.postMessage(
      { magpie: 1, event: 'theme', data: theme },
      frameOriginPolicy.targetOrigin,
    );
  }, [frameOriginPolicy, handshakeDone, session, theme]);

  React.useEffect(() => {
    if (!session || !handshakeDone) {
      return;
    }
    iframeRef.current?.contentWindow?.postMessage(
      { magpie: 1, event: 'visibility', data: { visible: isActive } },
      frameOriginPolicy.targetOrigin,
    );
  }, [frameOriginPolicy, handshakeDone, isActive, session]);

  const gatewayFilterKey = React.useMemo(
    () => JSON.stringify(gatewayFilter),
    [gatewayFilter],
  );

  // Send the latest filter right after the handshake and on every change; the
  // serialized key keeps identical re-renders from spamming the iframe.
  React.useEffect(() => {
    if (!session || !handshakeDone) {
      lastFilterKeyRef.current = null;
      return;
    }
    if (lastFilterKeyRef.current === gatewayFilterKey) {
      return;
    }
    const frameWindow = iframeRef.current?.contentWindow;
    if (!frameWindow) {
      return;
    }
    lastFilterKeyRef.current = gatewayFilterKey;
    frameWindow.postMessage(
      { magpie: 1, event: 'gatewayFilter', data: gatewayFilter },
      frameOriginPolicy.targetOrigin,
    );
  }, [frameOriginPolicy, gatewayFilter, gatewayFilterKey, handshakeDone, session]);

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
      const message = event.data as WidgetBridgeMessage | null;
      if (!message || message.magpie !== 1) {
        return;
      }
      if (frameOriginPolicy.allowSameOrigin && event.origin !== frameOriginPolicy.eventOrigin) {
        return;
      }

      // A widget's height report carries no nonce; it changes only this frame's
      // own box, so the source check above is its whole trust boundary.
      if (message.method === 'size') {
        const reported = Number(message.params?.height);
        if (Number.isFinite(reported)) {
          setFrameHeight(clampWidgetHeight(reported));
        }
        return;
      }
      if (message.event === 'size') {
        const reported = Number(message.data?.height);
        if (Number.isFinite(reported)) {
          setFrameHeight(clampWidgetHeight(reported));
        }
        return;
      }
      if (!bridgeNonce || message.nonce !== bridgeNonce) {
        return;
      }

      if (message.method === 'error') {
        if (helloTimerRef.current !== null) {
          window.clearTimeout(helloTimerRef.current);
          helloTimerRef.current = null;
        }
        closeOwnSession();
        setBridgeError({
          kind: 'page',
          detail: String(message.params?.message ?? t('plugins.pageHost.errorFallback')),
        });
        return;
      }

      const requestId = message.id;
      if (requestId === undefined || requestId === null || !message.method) {
        return;
      }

      const respond = (payload: PluginBridgeResponse) => {
        iframe.contentWindow?.postMessage(
          { magpie: 1, id: requestId, ...payload },
          frameOriginPolicy.targetOrigin,
        );
      };

      const handleRequest = async (): Promise<PluginBridgeResponse> => {
        const params = message.params ?? {};
        if (message.method !== 'hello' && !handshakeRef.current) {
          return { ok: false, error: 'hello required before bridge requests' };
        }
        switch (message.method) {
          case 'hello': {
            if (helloTimerRef.current !== null) {
              window.clearTimeout(helloTimerRef.current);
              helloTimerRef.current = null;
            }
            handshakeRef.current = true;
            setHandshakeDone(true);
            setBridgeError((current) => (current?.kind === 'timeout' ? null : current));
            const current = liveRef.current;
            const context = kind === 'plugin_panel'
              ? {
                  pluginId,
                  panelId: widgetId,
                  widgetId,
                  slot: 'usage',
                  kind: 'gateway_panel',
                }
              : {
                  pluginId,
                  widgetId,
                  slot: 'gateway',
                  kind: 'gateway_widget',
                };
            return {
              ok: true,
              result: {
                dark: current.theme.dark,
                lang: current.theme.lang,
                tokens: current.theme.tokens,
                context,
                service: session.serviceUrl ?? null,
                visible: current.active,
              },
            };
          }
          case 'options.get':
            return { ok: true, result: optionsRef.current ?? {} };
          case 'options.set': {
            const nextOptions = isPluginBridgeRecord(params.options) ? params.options : params;
            const stored = await setPluginPageBridgeOptions(pluginId, nextOptions);
            optionsRef.current = stored;
            liveRef.current.onOptionsChanged?.(pluginId, stored);
            return { ok: true, result: stored };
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
              pluginId,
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
              pluginId,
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
              pluginId,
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
              pluginId,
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
              pluginId,
              op: 'list',
              prefix: typeof params.prefix === 'string' ? params.prefix : undefined,
            });
            return { ok: true, result };
          }
          case 'storage.clear': {
            await invokePluginPageKv({ pluginId, op: 'clear' });
            return { ok: true, result: { ok: true } };
          }
          case 'files.readText': {
            const path = requirePluginBridgeString(params.path);
            if (!path) {
              return { ok: false, error: 'files.readText requires a non-empty path' };
            }
            const result = await invokePluginPageFiles({
              pluginId,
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
              pluginId,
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
              pluginId,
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
              pluginId,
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
              pluginId,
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
              pluginId,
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
              pluginId,
              op: 'delete',
              path,
            });
            return { ok: true, result };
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
            liveRef.current.onOpenInstall?.(packageName);
            return { ok: true, result: true };
          }
          default: {
            const channelsResponse = await handleExtensionChannelsBridgeRequest(
              pluginId,
              message.method ?? '',
              params,
            );
            if (channelsResponse) {
              return channelsResponse;
            }
            const gatewayResponse = await handleExtensionGatewayBridgeRequest(
              pluginId,
              message.method ?? '',
              params,
            );
            if (gatewayResponse) {
              return gatewayResponse;
            }
            const notifyResponse = await handleExtensionNotifyBridgeRequest(
              pluginId,
              message.method ?? '',
              params,
            );
            if (notifyResponse) {
              return notifyResponse;
            }
            return { ok: false, error: `unknown bridge method: ${message.method}` };
          }
        }
      };

      void handleRequest().then(respond).catch((requestError) => {
        respond({ ok: false, error: formatPluginError(requestError) });
      });
    };

    window.addEventListener('message', handleMessage);
    return () => window.removeEventListener('message', handleMessage);
  }, [bridgeNonce, closeOwnSession, frameOriginPolicy, kind, pluginId, session, t, widgetId]);

  const handleRetry = React.useCallback(() => {
    if (helloTimerRef.current !== null) {
      window.clearTimeout(helloTimerRef.current);
      helloTimerRef.current = null;
    }
    handshakeRef.current = false;
    loadCountRef.current = 0;
    lastFilterKeyRef.current = null;
    setBridgeError(null);
    setHandshakeDone(false);
    setOpenError(null);
    setSession(null);
    setLoading(true);
    setFrameKey((current) => current + 1);
  }, []);

  const unavailableFromOpenError = openError !== null && isUnavailableOpenError(openError);
  const showUnavailable = unavailable || unavailableFromOpenError;
  const hasError = !showUnavailable && (openError !== null || bridgeError !== null);
  const showFrame = Boolean(session) && !showUnavailable && !hasError && frameSrc !== null;
  const showLoading = !showUnavailable && !hasError && (loading || !session);
  const errorTitle = bridgeError?.kind === 'navigation'
    ? t('plugins.pageHost.navigationBlockedTitle')
    : t('gateway.page.statistics.dashboard.pluginWidget.failedTitle');
  const errorDetail = openError ?? bridgeError?.detail ?? '';
  const bodyHeight = showUnavailable
    ? Math.max(MIN_UNAVAILABLE_HEIGHT, Math.min(preferredHeight, DEFAULT_WIDGET_HEIGHT))
    : hasError
      ? Math.max(frameHeight, preferredHeight)
      : frameHeight;

  return (
    <div className={styles.widget}>
      <WidgetHeader
        title={title}
        pluginName={pluginName}
        headerActions={headerActions}
      />
      <div className={styles.body} style={{ height: bodyHeight }}>
        {showFrame && frameSrc ? (
          <iframe
            key={frameKey}
            ref={iframeRef}
            className={styles.iframe}
            src={frameSrc}
            title={title}
            sandbox={frameOriginPolicy.allowSameOrigin
              ? 'allow-scripts allow-same-origin'
              : 'allow-scripts'}
            referrerPolicy="no-referrer"
            onLoad={handleFrameLoad}
          />
        ) : null}
        {showLoading ? (
          <div className={styles.placeholder} role="status">
            <Spin size="small" />
            <span>{t('gateway.page.statistics.dashboard.pluginWidget.loading')}</span>
          </div>
        ) : null}
        {showUnavailable ? (
          <div className={styles.placeholder} role="status">
            <span className={styles.placeholderTitle}>
              {t('gateway.page.statistics.dashboard.pluginWidget.unavailableTitle')}
            </span>
            <span className={styles.description}>
              {t('gateway.page.statistics.dashboard.pluginWidget.unavailableDescription')}
            </span>
            {onReplace || onRemove ? (
              <div className={styles.actionsRow}>
                {onReplace ? (
                  <button
                    type="button"
                    className={styles.actionButton}
                    onClick={onReplace}
                  >
                    {t('gateway.page.statistics.dashboard.pluginWidget.replace')}
                  </button>
                ) : null}
                {onRemove ? (
                  <button
                    type="button"
                    className={styles.actionButton}
                    onClick={onRemove}
                  >
                    {t('gateway.page.statistics.dashboard.pluginWidget.remove')}
                  </button>
                ) : null}
              </div>
            ) : null}
          </div>
        ) : null}
        {hasError ? (
          <div className={styles.placeholder} role="alert">
            <span className={styles.errorTitle}>{errorTitle}</span>
            {errorDetail ? (
              <span className={styles.placeholderDetail}>{errorDetail}</span>
            ) : null}
            <div className={styles.actionsRow}>
              <button
                type="button"
                className={styles.actionButton}
                onClick={handleRetry}
              >
                <RefreshCw size={13} aria-hidden="true" />
                <span>{t('gateway.page.statistics.dashboard.pluginWidget.retry')}</span>
              </button>
            </div>
          </div>
        ) : null}
      </div>
    </div>
  );
};

const GatewayPluginWidgetFrame: React.FC<GatewayPluginWidgetFrameProps> = (props) => {
  const { t } = useTranslation();
  return (
    <GatewayPluginWidgetErrorBoundary
      widgetKey={`${props.kind}:${props.pluginId}:${props.widgetId}`}
      title={props.title}
      pluginName={props.pluginName}
      headerActions={props.headerActions}
      fallbackHeight={resolvePreferredHeight(props.height, props.defaultHeight)}
      fallbackTitle={t('gateway.page.statistics.dashboard.pluginWidget.failedTitle')}
      retryLabel={t('gateway.page.statistics.dashboard.pluginWidget.retry')}
    >
      <GatewayPluginWidgetFrameInner {...props} />
    </GatewayPluginWidgetErrorBoundary>
  );
};

export { GatewayPluginWidgetFrame };
export default GatewayPluginWidgetFrame;
