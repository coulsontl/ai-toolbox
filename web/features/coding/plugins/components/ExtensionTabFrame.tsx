import React from 'react';
import { Checkbox, Modal, Spin } from '@/ui';
import { RefreshCw } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { platform } from '@tauri-apps/plugin-os';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { useSettingsStore } from '@/stores';
import { resolveCssToPhysicalScale } from '@/utils/uiZoom';
import {
  approvePluginDeclaredFsRoot,
  cancelPluginExtensionProcess,
  clearPluginExtensionTrayItems,
  confirmPluginExtensionProcess,
  copyPluginPageImage,
  destroyPluginExtensionWebview,
  getPluginExtensionTrayItems,
  invokePluginExtensionFs,
  invokePluginExtensionNetFetch,
  invokePluginExtensionSqlite,
  invokePluginPageFiles,
  invokePluginPageKv,
  listPluginDeclaredFsRoots,
  listPluginExtensionGrants,
  listPluginExtensionProcessGrants,
  mountPluginExtensionWebview,
  navigatePluginExtensionWebview,
  openPluginExtensionWebviewWindow,
  preparePluginExtensionProcess,
  readPluginPageBridge,
  registerPluginPickedFsGrant,
  reloadPluginExtensionWebview,
  revokePluginExtensionGrant,
  revokePluginExtensionProcessGrant,
  savePluginPageImage,
  setPluginExtensionTrayItems,
  setPluginExtensionWebviewBounds,
  setPluginExtensionWebviewVisible,
  setPluginPageBridgeOptions,
  type DeclaredFsRootStatus,
  type ExtensionFsRequest,
  type ExtensionNetRequest,
  type ExtensionProcessPrepareInput,
  type ExtensionSqliteRequest,
  type ExtensionWebviewBounds,
  type PluginPageSession,
  type PluginTrayMenuItem,
  type PreparedProcessRequest,
  type RegisteredPluginTab,
} from '@/services';
import InlineNotice from '@/components/common/InlineNotice';
import {
  isPluginBridgeRecord,
  readPluginBridgeImagePayload,
  requirePluginBridgeString,
  type PluginBridgeResponse,
} from '../utils/pluginBridge';
import { subscribeExtensionTrayClicks } from '../utils/extensionTrayEvents';
import {
  subscribeExtensionTaskStatusChanges,
  subscribeExtensionTaskTriggers,
} from '../utils/extensionTaskEvents';
import { handleExtensionTaskBridgeRequest } from '../utils/extensionTaskBridge';
import { handleExtensionChannelsBridgeRequest } from '../utils/extensionChannelsBridge';
import { handleExtensionGatewayBridgeRequest } from '../utils/extensionGatewayBridge';
import { handleExtensionNotifyBridgeRequest } from '../utils/extensionNotifyBridge';
import { resolvePluginPageFrameOriginPolicy } from '../utils/pluginPageBridgeGuard';
import {
  formatPluginError,
  getPluginTabTitle,
  pickLocalizedText,
} from '../utils/pluginFormatters';
import type { PluginBridgeTheme } from '../utils/pluginPageTheme';
import styles from './ExtensionTabFrame.module.less';

const HELLO_TIMEOUT_MS = 10_000;
const BOUNDS_SYNC_DELAY_MS = 100;

interface BridgeError {
  kind: 'timeout' | 'page' | 'navigation';
  detail: string;
}

interface ExtensionTabFrameProps {
  tab: RegisteredPluginTab;
  session: PluginPageSession | null;
  sessionLoading: boolean;
  sessionError: string | null;
  visible: boolean;
  theme: PluginBridgeTheme;
  options: Record<string, unknown> | null;
  onRetrySession: () => void;
  onOptionsChanged: (pluginId: string, options: Record<string, unknown>) => void;
}

/** One host-owned native webview mounted by the tab's page. */
interface WebviewSlot {
  slotId: string;
  /** Rectangle relative to the plugin page's own viewport. */
  relBounds: ExtensionWebviewBounds;
  /** The page's requested visibility, independent of tab/modal visibility. */
  logicalVisible: boolean;
  /** Last value handed to Rust, used to skip duplicate native calls. */
  sentVisible: boolean | null;
}

const readFiniteNumber = (value: unknown): number | null => {
  const parsed = typeof value === 'number' ? value : Number(value);
  return Number.isFinite(parsed) ? parsed : null;
};

const readBounds = (value: unknown): ExtensionWebviewBounds | null => {
  if (!isPluginBridgeRecord(value)) {
    return null;
  }
  const x = readFiniteNumber(value.x);
  const y = readFiniteNumber(value.y);
  const width = readFiniteNumber(value.width);
  const height = readFiniteNumber(value.height);
  if (x === null || y === null || width === null || height === null) {
    return null;
  }
  return { x, y, width, height };
};

const readStringRecord = (value: unknown): Record<string, string> => {
  if (!isPluginBridgeRecord(value)) {
    return {};
  }
  const record: Record<string, string> = {};
  for (const [key, entry] of Object.entries(value)) {
    if (typeof entry === 'string') {
      record[key] = entry;
    }
  }
  return record;
};

const optionalNumber = (value: unknown): number | undefined => {
  const parsed = readFiniteNumber(value);
  return parsed === null ? undefined : parsed;
};

/**
 * One full-window plugin tab. It owns the Magpie Bridge v1 endpoint of its
 * iframe and extends it with the host's extension capabilities: approved
 * filesystem grants, read-only SQLite, allow-listed HTTP and native child
 * webviews. Every capability is forwarded to a typed Tauri command; nothing is
 * answered before `hello`.
 */
const ExtensionTabFrame: React.FC<ExtensionTabFrameProps> = ({
  tab,
  session,
  sessionLoading,
  sessionError,
  visible,
  theme,
  options,
  onRetrySession,
  onOptionsChanged,
}) => {
  const { t, i18n } = useTranslation();
  const title = getPluginTabTitle(tab, i18n.language);
  const uiZoom = useSettingsStore((state) => state.uiZoom);
  const currentPlatform = React.useMemo(() => platform(), []);
  const iframeRef = React.useRef<HTMLIFrameElement | null>(null);
  const helloTimerRef = React.useRef<number | null>(null);
  const handshakeRef = React.useRef(false);
  const loadCountRef = React.useRef(0);
  const slotsRef = React.useRef(new Map<string, WebviewSlot>());
  const boundsTimerRef = React.useRef<number | null>(null);
  const deliveredTraySeqRef = React.useRef(0);
  const deliveredTaskSeqRef = React.useRef(0);
  const [frameKey, setFrameKey] = React.useState(0);
  const [handshakeDone, setHandshakeDone] = React.useState(false);
  const [bridgeError, setBridgeError] = React.useState<BridgeError | null>(null);
  const [approvalRoot, setApprovalRoot] = React.useState<DeclaredFsRootStatus | null>(null);
  const [approvalBusy, setApprovalBusy] = React.useState(false);
  const approvalResolverRef = React.useRef<
    ((response: PluginBridgeResponse) => void) | null
  >(null);
  const [approvalProcess, setApprovalProcessState] =
    React.useState<PreparedProcessRequest | null>(null);
  const approvalProcessRef = React.useRef<PreparedProcessRequest | null>(null);
  const processApprovalResolverRef = React.useRef<
    ((response: PluginBridgeResponse) => void) | null
  >(null);
  const [processApprovalBusy, setProcessApprovalBusy] = React.useState(false);
  const [rememberProcess, setRememberProcess] = React.useState(false);
  const setApprovalProcess = React.useCallback((value: PreparedProcessRequest | null) => {
    approvalProcessRef.current = value;
    setApprovalProcessState(value);
  }, []);
  // The bridge listener is bound once per iframe; capabilities read the latest
  // props through this ref instead of a stale closure.
  const liveRef = React.useRef({ theme, options, visible, onOptionsChanged });
  React.useLayoutEffect(() => {
    liveRef.current = { theme, options, visible, onOptionsChanged };
  }, [onOptionsChanged, options, theme, visible]);
  const overlayOpenRef = React.useRef(false);
  overlayOpenRef.current = approvalRoot !== null || approvalProcess !== null;
  // A bridged page that failed or navigated away owns nothing on screen; its
  // native children must not outlive the iframe they were positioned against.
  const frameBlockedRef = React.useRef(false);
  frameBlockedRef.current = Boolean(sessionError) || bridgeError !== null;

  const describeError = React.useCallback(
    (error: unknown) => formatPluginError(error),
    [],
  );

  const sessionUrl = session?.url ?? null;

  // Static extension pages may opt into an isolated `allow-same-origin`
  // origin. The guard also rejects same-origin `session.url`, so the frame
  // never gains panel-origin access.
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
    setHandshakeDone(false);
    setBridgeError(null);
  }, [frameKey, sessionUrl]);

  const physicalBounds = React.useCallback(
    (relative: ExtensionWebviewBounds): ExtensionWebviewBounds => {
      const iframe = iframeRef.current;
      const rect = iframe?.getBoundingClientRect();
      const left = rect?.left ?? 0;
      const top = rect?.top ?? 0;
      const physicalScale = resolveCssToPhysicalScale(
        window.devicePixelRatio || 1,
        uiZoom,
        currentPlatform,
      );
      return {
        x: (left + relative.x) * physicalScale,
        y: (top + relative.y) * physicalScale,
        width: Math.max(1, relative.width * physicalScale),
        height: Math.max(1, relative.height * physicalScale),
      };
    },
    [currentPlatform, uiZoom],
  );

  const sendSlotBounds = React.useCallback(async (slot: WebviewSlot) => {
    try {
      await setPluginExtensionWebviewBounds({
        pluginId: tab.pluginId,
        slotId: slot.slotId,
        bounds: physicalBounds(slot.relBounds),
      });
    } catch {
      // A webview the page already tore down is not an error worth reporting.
    }
  }, [physicalBounds, tab.pluginId]);

  const setSlotVisible = React.useCallback((slot: WebviewSlot, nextVisible: boolean) => {
    if (slot.sentVisible === nextVisible) {
      return;
    }
    slot.sentVisible = nextVisible;
    void setPluginExtensionWebviewVisible({
      pluginId: tab.pluginId,
      slotId: slot.slotId,
      visible: nextVisible,
    }).catch(() => {
      // Forget the optimistic value so a later sync retries; the webview may
      // also already be gone, which is harmless.
      if (slot.sentVisible === nextVisible) {
        slot.sentVisible = null;
      }
    });
  }, [tab.pluginId]);

  const slotsShouldShow = React.useCallback(
    () => liveRef.current.visible
      && !overlayOpenRef.current
      && !frameBlockedRef.current,
    [],
  );

  const syncSlotVisibility = React.useCallback(() => {
    const active = slotsShouldShow();
    for (const slot of slotsRef.current.values()) {
      const desired = active && slot.logicalVisible;
      setSlotVisible(slot, desired);
      if (desired) {
        void sendSlotBounds(slot);
      }
    }
  }, [sendSlotBounds, setSlotVisible, slotsShouldShow]);

  const scheduleBoundsSync = React.useCallback(() => {
    if (boundsTimerRef.current !== null) {
      return;
    }
    boundsTimerRef.current = window.setTimeout(() => {
      boundsTimerRef.current = null;
      if (!slotsShouldShow()) {
        return;
      }
      for (const slot of slotsRef.current.values()) {
        if (slot.logicalVisible) {
          void sendSlotBounds(slot);
        }
      }
    }, BOUNDS_SYNC_DELAY_MS);
  }, [sendSlotBounds, slotsShouldShow]);

  /** Hide every native child before an in-app modal or system dialog opens. */
  const hideSlotsForOverlay = React.useCallback(async () => {
    const calls: Array<Promise<void>> = [];
    for (const slot of slotsRef.current.values()) {
      slot.sentVisible = false;
      calls.push(
        setPluginExtensionWebviewVisible({
          pluginId: tab.pluginId,
          slotId: slot.slotId,
          visible: false,
        }).catch(() => {
          if (slot.sentVisible === false) {
            slot.sentVisible = null;
          }
        }),
      );
    }
    await Promise.all(calls);
  }, [tab.pluginId]);

  const destroyAllSlots = React.useCallback(() => {
    for (const slot of slotsRef.current.values()) {
      void destroyPluginExtensionWebview(tab.pluginId, slot.slotId).catch(() => undefined);
    }
    slotsRef.current.clear();
  }, [tab.pluginId]);

  // A reloaded page or a replaced session owns no old webviews.
  React.useEffect(() => () => {
    destroyAllSlots();
  }, [destroyAllSlots, frameKey, sessionUrl]);

  React.useEffect(() => () => {
    const resolver = approvalResolverRef.current;
    approvalResolverRef.current = null;
    resolver?.({ ok: false, error: 'User denied filesystem access' });
    const processResolver = processApprovalResolverRef.current;
    processApprovalResolverRef.current = null;
    const pendingProcess = approvalProcessRef.current;
    approvalProcessRef.current = null;
    processResolver?.({ ok: false, error: 'User denied process execution' });
    if (pendingProcess) {
      void cancelPluginExtensionProcess(tab.pluginId, pendingProcess.approvalToken).catch(
        () => undefined,
      );
    }
  }, [tab.pluginId]);

  // Keep native webviews aligned with layout changes of the host frame.
  React.useEffect(() => {
    if (!sessionUrl) {
      return undefined;
    }
    const handleResize = () => scheduleBoundsSync();
    window.addEventListener('resize', handleResize);
    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined' && iframeRef.current) {
      observer = new ResizeObserver(handleResize);
      observer.observe(iframeRef.current);
    }
    return () => {
      window.removeEventListener('resize', handleResize);
      observer?.disconnect();
      if (boundsTimerRef.current !== null) {
        window.clearTimeout(boundsTimerRef.current);
        boundsTimerRef.current = null;
      }
    };
  }, [frameKey, scheduleBoundsSync, sessionUrl]);

  // Interface zoom changes the physical size of the same CSS rectangle; resend
  // the active slots' bounds so native children stay aligned with the frame.
  React.useEffect(() => {
    if (!slotsShouldShow()) {
      return;
    }
    for (const slot of slotsRef.current.values()) {
      if (slot.logicalVisible) {
        void sendSlotBounds(slot);
      }
    }
  }, [sendSlotBounds, slotsShouldShow, uiZoom]);

  // Tab switches, KeepAlive hiding and modal overlays all hide native child
  // webviews; becoming visible again re-applies bounds before showing them.
  React.useEffect(() => {
    const active = visible
      && !approvalRoot
      && !approvalProcess
      && !sessionError
      && !bridgeError;
    for (const slot of slotsRef.current.values()) {
      const desired = active && slot.logicalVisible;
      setSlotVisible(slot, desired);
      if (desired) {
        window.requestAnimationFrame(() => {
          void sendSlotBounds(slot);
        });
      }
    }
  }, [
    approvalProcess,
    approvalRoot,
    bridgeError,
    sendSlotBounds,
    sessionError,
    setSlotVisible,
    visible,
  ]);

  const denyPendingApproval = React.useCallback((error: string) => {
    const resolver = approvalResolverRef.current;
    approvalResolverRef.current = null;
    if (resolver) {
      setApprovalBusy(false);
      setApprovalRoot(null);
      resolver({ ok: false, error });
    }
    const processResolver = processApprovalResolverRef.current;
    processApprovalResolverRef.current = null;
    const pendingProcess = approvalProcessRef.current;
    if (pendingProcess) {
      setApprovalProcess(null);
    }
    setProcessApprovalBusy(false);
    if (processResolver) {
      processResolver({ ok: false, error });
    }
    if (pendingProcess) {
      void cancelPluginExtensionProcess(tab.pluginId, pendingProcess.approvalToken).catch(
        () => undefined,
      );
    }
  }, [setApprovalProcess, tab.pluginId]);

  // A failed page is about to be replaced by the error placeholder; it may not
  // keep a pending approval or native children alive.
  React.useEffect(() => {
    if (!bridgeError) {
      return;
    }
    denyPendingApproval(bridgeError.detail);
    destroyAllSlots();
  }, [bridgeError, denyPendingApproval, destroyAllSlots]);

  const handleFrameLoad = React.useCallback(() => {
    loadCountRef.current += 1;
    if (loadCountRef.current <= 1) {
      return;
    }
    if (helloTimerRef.current !== null) {
      window.clearTimeout(helloTimerRef.current);
      helloTimerRef.current = null;
    }
    handshakeRef.current = false;
    setHandshakeDone(false);
    denyPendingApproval('Page reloaded before access was approved');
    destroyAllSlots();
    setBridgeError({
      kind: 'navigation',
      detail: t('plugins.pageHost.navigationBlockedDetail'),
    });
  }, [denyPendingApproval, destroyAllSlots, t]);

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
  }, [frameKey, i18n, sessionUrl, visible]);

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
      { magpie: 1, event: 'visibility', data: { visible } },
      frameOriginPolicy.targetOrigin,
    );
  }, [frameOriginPolicy, handshakeDone, session, visible]);

  // Tray clicks arrive window-wide; forward only this tab's clicks after the
  // page handshake and drop duplicates that raced a queued delivery.
  React.useEffect(() => {
    if (!session || !handshakeDone) {
      return undefined;
    }
    return subscribeExtensionTrayClicks(tab.pluginId, tab.tabId, (payload) => {
      if (payload.seq <= deliveredTraySeqRef.current) {
        return;
      }
      deliveredTraySeqRef.current = payload.seq;
      iframeRef.current?.contentWindow?.postMessage(
        { magpie: 1, nonce: bridgeNonce, event: 'trayClick', data: payload },
        frameOriginPolicy.targetOrigin,
      );
    });
  }, [bridgeNonce, frameOriginPolicy, handshakeDone, session, tab.pluginId, tab.tabId]);

  // Event-runner triggers and task status changes arrive window-wide; forward
  // only this plugin tab's events after the page handshake. Triggers queued
  // before the handshake are drained by the subscription itself.
  React.useEffect(() => {
    if (!session || !handshakeDone) {
      return undefined;
    }
    return subscribeExtensionTaskTriggers(tab.pluginId, tab.tabId, (payload) => {
      if (payload.seq <= deliveredTaskSeqRef.current) {
        return;
      }
      deliveredTaskSeqRef.current = payload.seq;
      iframeRef.current?.contentWindow?.postMessage(
        { magpie: 1, nonce: bridgeNonce, event: 'taskTrigger', data: payload },
        frameOriginPolicy.targetOrigin,
      );
    });
  }, [bridgeNonce, frameOriginPolicy, handshakeDone, session, tab.pluginId, tab.tabId]);

  React.useEffect(() => {
    if (!session || !handshakeDone) {
      return undefined;
    }
    return subscribeExtensionTaskStatusChanges(tab.pluginId, (payload) => {
      iframeRef.current?.contentWindow?.postMessage(
        { magpie: 1, nonce: bridgeNonce, event: 'taskStatusChange', data: payload },
        frameOriginPolicy.targetOrigin,
      );
    });
  }, [bridgeNonce, frameOriginPolicy, handshakeDone, session, tab.pluginId]);

  const settleApproval = React.useCallback((response: PluginBridgeResponse) => {
    const resolver = approvalResolverRef.current;
    approvalResolverRef.current = null;
    setApprovalBusy(false);
    setApprovalRoot(null);
    resolver?.(response);
  }, []);

  const handleApproveDeclaredRoot = React.useCallback(async (
    declaredId: string,
  ): Promise<PluginBridgeResponse> => {
    if (approvalResolverRef.current) {
      return { ok: false, error: 'Another filesystem approval is already pending' };
    }
    const roots = await listPluginDeclaredFsRoots(tab.pluginId);
    const root = roots.find((candidate) => candidate.id === declaredId);
    if (!root) {
      return { ok: false, error: `Unknown declared root '${declaredId}'` };
    }
    // Already approved: answer the stored grant without asking again.
    if (root.approved) {
      try {
        const grants = await listPluginExtensionGrants(tab.pluginId);
        const existing = grants.find(
          (grant) => grant.id === root.grantId || grant.declaredId === declaredId,
        );
        if (existing) {
          return { ok: true, result: existing };
        }
        const grant = await approvePluginDeclaredFsRoot(tab.pluginId, declaredId);
        return { ok: true, result: grant };
      } catch (error) {
        return { ok: false, error: describeError(error) };
      }
    }

    // Native child webviews float above this window; hide them before an
    // in-app confirmation can be covered by the page's own embeds.
    await hideSlotsForOverlay();
    return new Promise<PluginBridgeResponse>((resolve) => {
      approvalResolverRef.current = resolve;
      setApprovalBusy(false);
      setApprovalRoot(root);
    });
  }, [describeError, hideSlotsForOverlay, tab.pluginId]);

  const handleAllowApproval = React.useCallback(async () => {
    if (!approvalRoot) {
      return;
    }
    setApprovalBusy(true);
    try {
      const grant = await approvePluginDeclaredFsRoot(tab.pluginId, approvalRoot.id);
      settleApproval({ ok: true, result: grant });
    } catch (error) {
      settleApproval({ ok: false, error: describeError(error) });
    }
  }, [approvalRoot, describeError, settleApproval, tab.pluginId]);

  const handleDenyApproval = React.useCallback(() => {
    if (approvalBusy) {
      return;
    }
    settleApproval({ ok: false, error: 'User denied filesystem access' });
  }, [approvalBusy, settleApproval]);

  const settleProcessApproval = React.useCallback((response: PluginBridgeResponse) => {
    const resolver = processApprovalResolverRef.current;
    processApprovalResolverRef.current = null;
    setProcessApprovalBusy(false);
    setApprovalProcess(null);
    resolver?.(response);
  }, [setApprovalProcess]);

  const handleProcessApproval = React.useCallback(async (
    mode: 'launch' | 'exec',
    params: Record<string, unknown>,
  ): Promise<PluginBridgeResponse> => {
    if (processApprovalResolverRef.current) {
      return { ok: false, error: 'Another process approval is already pending' };
    }
    const request: ExtensionProcessPrepareInput = { mode };
    if (typeof params.path === 'string') request.path = params.path;
    if (typeof params.grantId === 'string') request.grantId = params.grantId;
    if (typeof params.relPath === 'string') request.relPath = params.relPath;
    if (Array.isArray(params.args)) {
      request.args = params.args.filter(
        (arg): arg is string => typeof arg === 'string',
      );
    }
    if (typeof params.cwd === 'string') request.cwd = params.cwd;
    if (typeof params.cwdGrantId === 'string') request.cwdGrantId = params.cwdGrantId;
    if (typeof params.cwdRelPath === 'string') request.cwdRelPath = params.cwdRelPath;
    const timeoutMs = optionalNumber(params.timeoutMs);
    if (timeoutMs !== undefined) request.timeoutMs = timeoutMs;
    if (typeof params.reason === 'string') request.reason = params.reason;

    let prepared: PreparedProcessRequest;
    try {
      prepared = await preparePluginExtensionProcess(tab.pluginId, request);
    } catch (error) {
      return { ok: false, error: describeError(error) };
    }
    // Already trusted with this exact executable and args: run without asking.
    if (prepared.alreadyApproved) {
      try {
        const result = await confirmPluginExtensionProcess(
          tab.pluginId,
          prepared.approvalToken,
          false,
        );
        return { ok: true, result };
      } catch (error) {
        return { ok: false, error: describeError(error) };
      }
    }

    // Native child webviews float above this window; hide them before an
    // in-app confirmation can be covered by the page's own embeds.
    await hideSlotsForOverlay();
    setRememberProcess(false);
    return new Promise<PluginBridgeResponse>((resolve) => {
      processApprovalResolverRef.current = resolve;
      setProcessApprovalBusy(false);
      setApprovalProcess(prepared);
    });
  }, [describeError, hideSlotsForOverlay, setApprovalProcess, tab.pluginId]);

  const handleAllowProcessApproval = React.useCallback(async () => {
    const pending = approvalProcessRef.current;
    if (!pending) {
      return;
    }
    setProcessApprovalBusy(true);
    try {
      const result = await confirmPluginExtensionProcess(
        tab.pluginId,
        pending.approvalToken,
        rememberProcess,
      );
      settleProcessApproval({ ok: true, result });
    } catch (error) {
      settleProcessApproval({ ok: false, error: describeError(error) });
    }
  }, [describeError, rememberProcess, settleProcessApproval, tab.pluginId]);

  const handleDenyProcessApproval = React.useCallback(() => {
    if (processApprovalBusy) {
      return;
    }
    const pending = approvalProcessRef.current;
    settleProcessApproval({ ok: false, error: 'User denied process execution' });
    if (pending) {
      void cancelPluginExtensionProcess(tab.pluginId, pending.approvalToken).catch(
        () => undefined,
      );
    }
  }, [processApprovalBusy, settleProcessApproval, tab.pluginId]);

  const handlePickGrant = React.useCallback(async (
    isDirectory: boolean,
    params: Record<string, unknown>,
  ): Promise<PluginBridgeResponse> => {
    const mode = params.mode === 'readwrite' ? 'readwrite' : 'read';
    const label = typeof params.label === 'string' ? params.label : '';
    const dialogTitle = typeof params.title === 'string' ? params.title : '';
    await hideSlotsForOverlay();
    try {
      const picked = await openDialog({
        directory: isDirectory,
        multiple: false,
        title: dialogTitle || undefined,
      });
      const path = Array.isArray(picked) ? picked[0] : picked;
      if (typeof path !== 'string' || !path) {
        return { ok: true, result: null };
      }
      const grant = await registerPluginPickedFsGrant({
        pluginId: tab.pluginId,
        path,
        kind: isDirectory ? 'dir' : 'file',
        mode,
        label,
      });
      return { ok: true, result: grant };
    } finally {
      // The system dialog is modal to the native window; restore the page's
      // own embeds as soon as it closes, unless a confirmation took over.
      if (!overlayOpenRef.current) {
        window.requestAnimationFrame(syncSlotVisibility);
      }
    }
  }, [hideSlotsForOverlay, syncSlotVisibility, tab.pluginId]);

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
        error?: string;
      } | null;
      if (!message || message.magpie !== 1) {
        return;
      }
      if (frameOriginPolicy.allowSameOrigin && event.origin !== frameOriginPolicy.eventOrigin) {
        return;
      }
      if (message.method === 'size') {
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
            return {
              ok: true,
              result: {
                dark: current.theme.dark,
                lang: current.theme.lang,
                tokens: current.theme.tokens,
                context: { pluginId: tab.pluginId, tabId: tab.tabId },
                service: session.serviceUrl ?? null,
                visible: current.visible,
              },
            };
          }
          case 'options.get':
            return { ok: true, result: liveRef.current.options ?? {} };
          case 'options.set': {
            const nextOptions = isPluginBridgeRecord(params.options) ? params.options : params;
            const stored = await setPluginPageBridgeOptions(tab.pluginId, nextOptions);
            liveRef.current = { ...liveRef.current, options: stored };
            liveRef.current.onOptionsChanged(tab.pluginId, stored);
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
              tab.pluginId,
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
              pluginId: tab.pluginId,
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
              pluginId: tab.pluginId,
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
              pluginId: tab.pluginId,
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
              pluginId: tab.pluginId,
              op: 'list',
              prefix: typeof params.prefix === 'string' ? params.prefix : undefined,
            });
            return { ok: true, result };
          }
          case 'storage.clear': {
            await invokePluginPageKv({ pluginId: tab.pluginId, op: 'clear' });
            return { ok: true, result: { ok: true } };
          }
          case 'files.readText': {
            const path = requirePluginBridgeString(params.path);
            if (!path) {
              return { ok: false, error: 'files.readText requires a non-empty path' };
            }
            const result = await invokePluginPageFiles({
              pluginId: tab.pluginId,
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
              pluginId: tab.pluginId,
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
              pluginId: tab.pluginId,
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
              pluginId: tab.pluginId,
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
              pluginId: tab.pluginId,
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
              pluginId: tab.pluginId,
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
              pluginId: tab.pluginId,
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
          case 'plugin.open':
            return {
              ok: false,
              error: 'plugin.open is not available in extension tabs',
            };

          // ---- host extension: approved filesystem and SQLite ---------------
          case 'extension.fs.listGrants':
            return {
              ok: true,
              result: await listPluginExtensionGrants(tab.pluginId),
            };
          case 'extension.fs.listDeclaredRoots':
            return {
              ok: true,
              result: await listPluginDeclaredFsRoots(tab.pluginId),
            };
          case 'extension.fs.approveDeclaredRoot': {
            const declaredId = requirePluginBridgeString(params.declaredId);
            if (!declaredId) {
              return {
                ok: false,
                error: 'extension.fs.approveDeclaredRoot requires a declaredId',
              };
            }
            return handleApproveDeclaredRoot(declaredId);
          }
          case 'extension.fs.pickDirectory':
            return handlePickGrant(true, params);
          case 'extension.fs.pickFile':
            return handlePickGrant(false, params);
          case 'extension.fs.revokeGrant': {
            const grantId = requirePluginBridgeString(params.grantId);
            if (!grantId) {
              return { ok: false, error: 'extension.fs.revokeGrant requires a grantId' };
            }
            const revoked = await revokePluginExtensionGrant(tab.pluginId, grantId);
            return { ok: true, result: { revoked } };
          }
          case 'extension.fs.op': {
            const op = requirePluginBridgeString(params.op);
            const grantId = requirePluginBridgeString(params.grantId);
            if (!op || !grantId) {
              return {
                ok: false,
                error: 'extension.fs.op requires op and grantId',
              };
            }
            const request: ExtensionFsRequest = {
              op: op as ExtensionFsRequest['op'],
              grantId,
              relPath: typeof params.relPath === 'string' ? params.relPath : '',
            };
            if (typeof params.recursive === 'boolean') {
              request.recursive = params.recursive;
            }
            const limit = optionalNumber(params.limit);
            if (limit !== undefined) request.limit = limit;
            const cursor = optionalNumber(params.cursor);
            if (cursor !== undefined) request.cursor = cursor;
            const offset = optionalNumber(params.offset);
            if (offset !== undefined) request.offset = offset;
            const maxBytes = optionalNumber(params.maxBytes);
            if (maxBytes !== undefined) request.maxBytes = maxBytes;
            if (typeof params.content === 'string') request.content = params.content;
            if (typeof params.base64 === 'string') request.base64 = params.base64;
            if (typeof params.from === 'string') request.from = params.from;
            if (typeof params.to === 'string') request.to = params.to;
            return {
              ok: true,
              result: await invokePluginExtensionFs(tab.pluginId, request),
            };
          }
          case 'extension.sqlite.op': {
            const op = requirePluginBridgeString(params.op);
            const grantId = requirePluginBridgeString(params.grantId);
            if (!op || !grantId) {
              return {
                ok: false,
                error: 'extension.sqlite.op requires op and grantId',
              };
            }
            const request: ExtensionSqliteRequest = {
              op: op as ExtensionSqliteRequest['op'],
              grantId,
              relPath: typeof params.relPath === 'string' ? params.relPath : '',
            };
            if (typeof params.table === 'string') request.table = params.table;
            if (typeof params.sql === 'string') request.sql = params.sql;
            if (Array.isArray(params.params)) request.params = params.params;
            const limit = optionalNumber(params.limit);
            if (limit !== undefined) request.limit = limit;
            const timeoutMs = optionalNumber(params.timeoutMs);
            if (timeoutMs !== undefined) request.timeoutMs = timeoutMs;
            return {
              ok: true,
              result: await invokePluginExtensionSqlite(tab.pluginId, request),
            };
          }

          // ---- host extension: allow-listed HTTP ---------------------------
          case 'extension.net.fetch': {
            const url = requirePluginBridgeString(params.url);
            if (!url) {
              return { ok: false, error: 'extension.net.fetch requires a url' };
            }
            const request: ExtensionNetRequest = {
              url,
              headers: readStringRecord(params.headers),
            };
            if (typeof params.method === 'string') request.method = params.method;
            if (typeof params.bodyText === 'string') request.bodyText = params.bodyText;
            if (typeof params.bodyBase64 === 'string') {
              request.bodyBase64 = params.bodyBase64;
            }
            const timeoutMs = optionalNumber(params.timeoutMs);
            if (timeoutMs !== undefined) request.timeoutMs = timeoutMs;
            if (typeof params.responseType === 'string') {
              request.responseType = params.responseType;
            }
            return {
              ok: true,
              result: await invokePluginExtensionNetFetch(tab.pluginId, request),
            };
          }

          // ---- host extension: approved process launches -------------------
          case 'extension.process.launch':
            return handleProcessApproval('launch', params);
          case 'extension.process.exec':
            return handleProcessApproval('exec', params);
          case 'extension.process.listGrants':
            return {
              ok: true,
              result: await listPluginExtensionProcessGrants(tab.pluginId),
            };
          case 'extension.process.revokeGrant': {
            const grantId = requirePluginBridgeString(params.grantId);
            if (!grantId) {
              return {
                ok: false,
                error: 'extension.process.revokeGrant requires a grantId',
              };
            }
            const revoked = await revokePluginExtensionProcessGrant(tab.pluginId, grantId);
            return { ok: true, result: { revoked } };
          }

          // ---- host extension: system-tray shortcut menu -------------------
          case 'extension.tray.setItems': {
            if (!Array.isArray(params.items)) {
              return {
                ok: false,
                error: 'extension.tray.setItems requires an items array',
              };
            }
            return {
              ok: true,
              result: await setPluginExtensionTrayItems(
                tab.pluginId,
                params.items as PluginTrayMenuItem[],
              ),
            };
          }
          case 'extension.tray.clear':
            await clearPluginExtensionTrayItems(tab.pluginId);
            return { ok: true, result: { ok: true } };
          case 'extension.tray.getItems':
            return {
              ok: true,
              result: await getPluginExtensionTrayItems(tab.pluginId),
            };

          // ---- host extension: native child webviews -----------------------
          case 'extension.webview.mount': {
            const slotId = requirePluginBridgeString(params.slotId);
            const url = requirePluginBridgeString(params.url);
            const bounds = readBounds(params.bounds);
            if (!slotId || !url || !bounds) {
              return {
                ok: false,
                error: 'extension.webview.mount requires slotId, url and bounds',
              };
            }
            const logicalVisible = params.visible !== false;
            const slot: WebviewSlot = {
              slotId,
              relBounds: bounds,
              logicalVisible,
              sentVisible: null,
            };
            slotsRef.current.set(slotId, slot);
            const show = slotsShouldShow() && logicalVisible;
            try {
              await mountPluginExtensionWebview({
                pluginId: tab.pluginId,
                slotId,
                url,
                profile: typeof params.profile === 'string' ? params.profile : null,
                bounds: physicalBounds(bounds),
                visible: show,
              });
              slot.sentVisible = show;
              return { ok: true, result: true };
            } catch (error) {
              slotsRef.current.delete(slotId);
              return { ok: false, error: describeError(error) };
            }
          }
          case 'extension.webview.setBounds': {
            const slotId = requirePluginBridgeString(params.slotId);
            const bounds = readBounds(params.bounds);
            if (!slotId || !bounds) {
              return {
                ok: false,
                error: 'extension.webview.setBounds requires slotId and bounds',
              };
            }
            const slot = slotsRef.current.get(slotId);
            if (slot) {
              slot.relBounds = bounds;
            }
            if (!slot || !slotsShouldShow() || !slot.logicalVisible) {
              return { ok: true, result: true };
            }
            await sendSlotBounds(slot);
            return { ok: true, result: true };
          }
          case 'extension.webview.setVisible': {
            const slotId = requirePluginBridgeString(params.slotId);
            if (!slotId) {
              return {
                ok: false,
                error: 'extension.webview.setVisible requires a slotId',
              };
            }
            const slot = slotsRef.current.get(slotId);
            if (!slot) {
              return { ok: false, error: `No webview slot '${slotId}'` };
            }
            slot.logicalVisible = params.visible !== false;
            setSlotVisible(slot, slotsShouldShow() && slot.logicalVisible);
            return { ok: true, result: true };
          }
          case 'extension.webview.navigate': {
            const slotId = requirePluginBridgeString(params.slotId);
            const url = requirePluginBridgeString(params.url);
            if (!slotId || !url) {
              return {
                ok: false,
                error: 'extension.webview.navigate requires slotId and url',
              };
            }
            await navigatePluginExtensionWebview({
              pluginId: tab.pluginId,
              slotId,
              url,
            });
            return { ok: true, result: true };
          }
          case 'extension.webview.reload': {
            const slotId = requirePluginBridgeString(params.slotId);
            if (!slotId) {
              return {
                ok: false,
                error: 'extension.webview.reload requires a slotId',
              };
            }
            await reloadPluginExtensionWebview({
              pluginId: tab.pluginId,
              slotId,
            });
            return { ok: true, result: true };
          }
          case 'extension.webview.unmount': {
            const slotId = requirePluginBridgeString(params.slotId);
            if (!slotId) {
              return {
                ok: false,
                error: 'extension.webview.unmount requires a slotId',
              };
            }
            slotsRef.current.delete(slotId);
            await destroyPluginExtensionWebview(tab.pluginId, slotId);
            return { ok: true, result: true };
          }
          case 'extension.webview.openWindow': {
            const slotId = requirePluginBridgeString(params.slotId);
            const url = requirePluginBridgeString(params.url);
            if (!slotId || !url) {
              return {
                ok: false,
                error: 'extension.webview.openWindow requires slotId and url',
              };
            }
            await openPluginExtensionWebviewWindow({
              pluginId: tab.pluginId,
              slotId,
              url,
              title: typeof params.title === 'string' ? params.title : null,
              profile: typeof params.profile === 'string' ? params.profile : null,
              width: optionalNumber(params.width) ?? null,
              height: optionalNumber(params.height) ?? null,
            });
            return { ok: true, result: true };
          }

          default: {
            const taskResponse = await handleExtensionTaskBridgeRequest(
              tab.pluginId,
              message.method ?? '',
              params,
              { tabId: tab.tabId },
            );
            if (taskResponse) {
              return taskResponse;
            }
            const channelsResponse = await handleExtensionChannelsBridgeRequest(
              tab.pluginId,
              message.method ?? '',
              params,
            );
            if (channelsResponse) {
              return channelsResponse;
            }
            const gatewayResponse = await handleExtensionGatewayBridgeRequest(
              tab.pluginId,
              message.method ?? '',
              params,
            );
            if (gatewayResponse) {
              return gatewayResponse;
            }
            const notifyResponse = await handleExtensionNotifyBridgeRequest(
              tab.pluginId,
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
    handleApproveDeclaredRoot,
    handlePickGrant,
    handleProcessApproval,
    physicalBounds,
    sendSlotBounds,
    session,
    setSlotVisible,
    slotsShouldShow,
    t,
    tab.pluginId,
    tab.tabId,
  ]);

  const handleReload = () => {
    handshakeRef.current = false;
    loadCountRef.current = 0;
    denyPendingApproval('Page reloaded before access was approved');
    setBridgeError(null);
    setHandshakeDone(false);
    setFrameKey((current) => current + 1);
  };

  const handleRetry = () => {
    if (sessionError) {
      onRetrySession();
      return;
    }
    handleReload();
  };

  const approvalKindLabel = approvalRoot
    ? approvalRoot.kind === 'file'
      ? t('plugins.grants.kindFile')
      : t('plugins.grants.kindDir')
    : '';
  const approvalModeLabel = approvalRoot
    ? approvalRoot.mode === 'readwrite'
      ? t('plugins.grants.modeReadWrite')
      : t('plugins.grants.modeRead')
    : '';
  const approvalTitle = approvalRoot
    ? pickLocalizedText(
      approvalRoot.labels,
      approvalRoot.label || approvalRoot.id,
      i18n.language,
    )
    : '';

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
    <div className={styles.frame} style={{ display: visible ? 'flex' : 'none' }}>
      <div className={styles.body}>
        {showFrame && session && frameSrc ? (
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

      <Modal
        open={approvalRoot !== null}
        title={t('plugins.grants.requestTitle')}
        width={560}
        okText={t('plugins.grants.allow')}
        cancelText={t('plugins.grants.deny')}
        confirmLoading={approvalBusy}
        closable={!approvalBusy}
        keyboard={!approvalBusy}
        mask={{ closable: !approvalBusy }}
        onOk={() => void handleAllowApproval()}
        onCancel={handleDenyApproval}
        rootClassName={styles.modalRoot}
      >
        <div className={styles.approvalBody}>
          <InlineNotice
            type="warning"
            title={t('plugins.grants.requestNotice', {
              plugin: tab.pluginName || tab.packageName,
            })}
          />
          {approvalRoot ? (
            <div className={styles.approvalDetail}>
              <div className={styles.approvalRow}>
                <span className={styles.approvalLabel}>{t('plugins.grants.label')}</span>
                <span>{approvalTitle}</span>
              </div>
              <div className={styles.approvalRow}>
                <span className={styles.approvalLabel}>{t('plugins.grants.path')}</span>
                <code className={styles.approvalPath}>{approvalRoot.path}</code>
              </div>
              <div className={styles.approvalRow}>
                <span className={styles.approvalLabel}>{t('plugins.grants.kind')}</span>
                <span>{approvalKindLabel}</span>
              </div>
              <div className={styles.approvalRow}>
                <span className={styles.approvalLabel}>{t('plugins.grants.mode')}</span>
                <span>{approvalModeLabel}</span>
              </div>
              {approvalRoot.reason ? (
                <div className={styles.approvalRow}>
                  <span className={styles.approvalLabel}>
                    {t('plugins.grants.reasonLabel')}
                  </span>
                  <span>{approvalRoot.reason}</span>
                </div>
              ) : null}
            </div>
          ) : null}
        </div>
      </Modal>

      <Modal
        open={approvalProcess !== null}
        title={t('plugins.process.requestTitle')}
        width={560}
        okText={t('plugins.process.allow')}
        cancelText={t('plugins.process.deny')}
        confirmLoading={processApprovalBusy}
        closable={!processApprovalBusy}
        keyboard={!processApprovalBusy}
        mask={{ closable: !processApprovalBusy }}
        onOk={() => void handleAllowProcessApproval()}
        onCancel={handleDenyProcessApproval}
        rootClassName={styles.modalRoot}
      >
        <div className={styles.approvalBody}>
          <InlineNotice
            type="warning"
            title={t('plugins.process.requestNotice', {
              plugin: tab.pluginName || tab.packageName,
            })}
          />
          {approvalProcess ? (
            <div className={styles.approvalDetail}>
              <div className={styles.approvalRow}>
                <span className={styles.approvalLabel}>
                  {t('plugins.process.executable')}
                </span>
                <code className={styles.approvalPath}>
                  {approvalProcess.executablePath}
                </code>
              </div>
              {approvalProcess.args.length > 0 ? (
                <div className={styles.approvalRow}>
                  <span className={styles.approvalLabel}>{t('plugins.process.args')}</span>
                  <code className={styles.approvalPath}>
                    {approvalProcess.args.join(' ')}
                  </code>
                </div>
              ) : null}
              <div className={styles.approvalRow}>
                <span className={styles.approvalLabel}>{t('plugins.process.cwd')}</span>
                <code className={styles.approvalPath}>{approvalProcess.cwd}</code>
              </div>
              <div className={styles.approvalRow}>
                <span className={styles.approvalLabel}>{t('plugins.process.mode')}</span>
                <span>
                  {approvalProcess.mode === 'exec'
                    ? t('plugins.process.modeExec')
                    : t('plugins.process.modeLaunch')}
                </span>
              </div>
              {approvalProcess.reason ? (
                <div className={styles.approvalRow}>
                  <span className={styles.approvalLabel}>
                    {t('plugins.process.reasonLabel')}
                  </span>
                  <span>{approvalProcess.reason}</span>
                </div>
              ) : null}
            </div>
          ) : null}
          <Checkbox
            checked={rememberProcess}
            onChange={(event) => setRememberProcess(event.target.checked)}
          >
            {t('plugins.process.remember')}
          </Checkbox>
        </div>
      </Modal>
    </div>
  );
};

export default ExtensionTabFrame;
