/**
 * Delivery of system-tray clicks from the host window to one extension tab.
 *
 * The tray event is window-wide, but a click belongs to one plugin tab. The
 * frame may not have finished its bridge handshake yet — a click often opens
 * `/workbench` in the first place — so clicks without a live subscriber wait in
 * a small bounded queue until a matching frame subscribes.
 */

import { listen } from '@tauri-apps/api/event';

/** One tray click emitted by Rust for a plugin tab. */
export interface ExtensionTrayClickPayload {
  /** Monotonic host sequence, used by the frame to drop duplicates. */
  seq: number;
  pluginId: string;
  /** `null` means the click did not target one specific tab. */
  tabId: string | null;
  itemId: string;
  checked: boolean;
}

type ExtensionTrayClickHandler = (payload: ExtensionTrayClickPayload) => void;

interface TraySubscription {
  pluginId: string;
  tabId: string;
  handler: ExtensionTrayClickHandler;
}

interface QueuedTrayClick {
  receivedAt: number;
  payload: ExtensionTrayClickPayload;
}

const TRAY_CLICK_EVENT = 'plugin-extension-tray-click';
const QUEUE_LIMIT = 32;
const QUEUE_TTL_MS = 30_000;

let listenPromise: Promise<void> | null = null;
let listenerReady = false;
const subscriptions = new Set<TraySubscription>();
const pendingClicks: QueuedTrayClick[] = [];

/** Validate one host event; malformed payloads are ignored outright. */
const readPayload = (raw: unknown): ExtensionTrayClickPayload | null => {
  if (!raw || typeof raw !== 'object') {
    return null;
  }
  const record = raw as Record<string, unknown>;
  if (
    typeof record.pluginId !== 'string'
    || typeof record.seq !== 'number'
    || !Number.isFinite(record.seq)
  ) {
    return null;
  }
  return {
    seq: record.seq,
    pluginId: record.pluginId,
    tabId: typeof record.tabId === 'string' ? record.tabId : null,
    itemId: typeof record.itemId === 'string' ? record.itemId : '',
    checked: record.checked === true,
  };
};

const matches = (
  payload: ExtensionTrayClickPayload,
  pluginId: string,
  tabId: string,
): boolean =>
  payload.pluginId === pluginId && (payload.tabId === null || payload.tabId === tabId);

/** Drop clicks older than the TTL; oldest entries are always at the front. */
const pruneExpired = (now = Date.now()) => {
  while (pendingClicks.length > 0 && now - pendingClicks[0].receivedAt > QUEUE_TTL_MS) {
    pendingClicks.shift();
  }
};

/** Keep only the newest clicks; a stale backlog is dropped oldest first. */
const enqueue = (payload: ExtensionTrayClickPayload) => {
  pendingClicks.push({ receivedAt: Date.now(), payload });
  while (pendingClicks.length > QUEUE_LIMIT) {
    pendingClicks.shift();
  }
};

/** One throwing page must not stop delivery to its siblings. */
const deliver = (
  subscribers: TraySubscription[],
  payload: ExtensionTrayClickPayload,
) => {
  for (const subscriber of subscribers) {
    try {
      subscriber.handler(payload);
    } catch {
      // A page handler is untrusted; swallow so other tabs still receive it.
    }
  }
};

const handleTrayClick = (payload: ExtensionTrayClickPayload) => {
  pruneExpired();
  const matching = Array.from(subscriptions).filter((subscriber) =>
    matches(payload, subscriber.pluginId, subscriber.tabId));
  if (matching.length === 0) {
    enqueue(payload);
    return;
  }
  deliver(matching, payload);
};

/**
 * Attach the window-wide listener once. Concurrent callers share the same
 * promise; a failed attach is reset so a later mount can retry.
 */
export const ensureExtensionTrayClickListener = (): Promise<void> => {
  if (listenerReady) {
    return Promise.resolve();
  }
  if (listenPromise) {
    return listenPromise;
  }
  listenPromise = listen<ExtensionTrayClickPayload>(TRAY_CLICK_EVENT, (event) => {
    const payload = readPayload(event.payload);
    if (payload) {
      handleTrayClick(payload);
    }
  })
    .then(() => {
      listenerReady = true;
      listenPromise = null;
    })
    .catch((error) => {
      listenPromise = null;
      listenerReady = false;
      throw error;
    });
  return listenPromise;
};

/**
 * Receive clicks for one plugin tab. Queued clicks matching this tab are
 * drained first (oldest sequence first, deduplicated), then live clicks flow
 * until the returned unsubscribe function runs.
 */
export const subscribeExtensionTrayClicks = (
  pluginId: string,
  tabId: string,
  handler: ExtensionTrayClickHandler,
): (() => void) => {
  // A frame may be the first thing to ask for the listener (for example after
  // a hot reload); failure is retried on the next MainLayout mount/subscribe.
  void ensureExtensionTrayClickListener().catch(() => undefined);

  pruneExpired();
  const drained: ExtensionTrayClickPayload[] = [];
  for (let index = pendingClicks.length - 1; index >= 0; index -= 1) {
    if (matches(pendingClicks[index].payload, pluginId, tabId)) {
      drained.push(pendingClicks[index].payload);
      pendingClicks.splice(index, 1);
    }
  }

  const subscription: TraySubscription = { pluginId, tabId, handler };
  subscriptions.add(subscription);

  drained.sort((left, right) => left.seq - right.seq);
  const deliveredSeqs = new Set<number>();
  for (const payload of drained) {
    if (deliveredSeqs.has(payload.seq)) {
      continue;
    }
    deliveredSeqs.add(payload.seq);
    deliver([subscription], payload);
  }

  return () => {
    subscriptions.delete(subscription);
  };
};
