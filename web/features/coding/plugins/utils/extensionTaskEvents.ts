/**
 * Delivery of scheduled-task events from the host window to plugin frames.
 *
 * `plugin-task-trigger` is emitted by the Rust event runner for one plugin tab;
 * it belongs to exactly one frame, which may not have finished its bridge
 * handshake yet. Triggers without a live subscriber therefore wait in a small
 * bounded queue until a matching frame subscribes.
 *
 * `plugin-tasks-changed` is window-wide and carries no target beyond the task
 * id and owning plugin, so status changes are broadcast to every subscriber of
 * that plugin (a malformed payload without `pluginId` is ignored).
 */

import { listen } from '@tauri-apps/api/event';

/** One `event` runner dispatch emitted by Rust. */
export interface ExtensionTaskTriggerPayload {
  /** Monotonic host sequence, used by the frame to drop duplicates. */
  seq: number;
  pluginId: string;
  taskId: string;
  pluginTaskId: string | null;
  /** `null` means the task did not target one specific tab. */
  tabId: string | null;
  runId: string;
  trigger: string;
  actionId: string | null;
  params: Record<string, unknown>;
}

/** One task mutation or terminal run state. */
export interface ExtensionTaskStatusChangePayload {
  pluginId: string | null;
  taskId: string;
  status: string | null;
  /** `registered` | `patched` | `deleted` | `run` | `stop` | `runs-cleared` | ... */
  change: string | null;
  error: string | null;
}

type ExtensionTaskTriggerHandler = (payload: ExtensionTaskTriggerPayload) => void;
type ExtensionTaskStatusChangeHandler = (payload: ExtensionTaskStatusChangePayload) => void;

interface TriggerSubscription {
  pluginId: string;
  tabId: string;
  handler: ExtensionTaskTriggerHandler;
}

interface StatusSubscription {
  pluginId: string;
  handler: ExtensionTaskStatusChangeHandler;
}

interface QueuedTrigger {
  receivedAt: number;
  payload: ExtensionTaskTriggerPayload;
}

const TRIGGER_EVENT = 'plugin-task-trigger';
const STATUS_EVENT = 'plugin-tasks-changed';
const QUEUE_LIMIT = 32;
const QUEUE_TTL_MS = 30_000;

let listenPromise: Promise<void> | null = null;
let listenerReady = false;
const triggerSubscriptions = new Set<TriggerSubscription>();
const statusSubscriptions = new Set<StatusSubscription>();
const pendingTriggers: QueuedTrigger[] = [];

const readRecord = (value: unknown): Record<string, unknown> | null =>
  value && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;

/** Validate one trigger; malformed payloads are ignored outright. */
const readTriggerPayload = (raw: unknown): ExtensionTaskTriggerPayload | null => {
  const record = readRecord(raw);
  if (!record) {
    return null;
  }
  if (
    typeof record.pluginId !== 'string'
    || typeof record.taskId !== 'string'
    || typeof record.runId !== 'string'
    || typeof record.seq !== 'number'
    || !Number.isFinite(record.seq)
  ) {
    return null;
  }
  return {
    seq: record.seq,
    pluginId: record.pluginId,
    taskId: record.taskId,
    pluginTaskId: typeof record.pluginTaskId === 'string' ? record.pluginTaskId : null,
    tabId: typeof record.tabId === 'string' ? record.tabId : null,
    runId: record.runId,
    trigger: typeof record.trigger === 'string' ? record.trigger : '',
    actionId: typeof record.actionId === 'string' ? record.actionId : null,
    params: readRecord(record.params) ?? {},
  };
};

/** Validate one status change. `pluginId` is required for routing. */
const readStatusPayload = (raw: unknown): ExtensionTaskStatusChangePayload | null => {
  const record = readRecord(raw);
  if (!record || typeof record.pluginId !== 'string' || typeof record.taskId !== 'string') {
    return null;
  }
  return {
    pluginId: record.pluginId,
    taskId: record.taskId,
    status: typeof record.status === 'string' ? record.status : null,
    change: typeof record.change === 'string' ? record.change : null,
    error: typeof record.error === 'string' ? record.error : null,
  };
};

const matchesTrigger = (
  payload: ExtensionTaskTriggerPayload,
  pluginId: string,
  tabId: string,
): boolean =>
  payload.pluginId === pluginId && (payload.tabId === null || payload.tabId === tabId);

/** Drop triggers older than the TTL; oldest entries are always at the front. */
const pruneExpired = (now = Date.now()) => {
  while (pendingTriggers.length > 0 && now - pendingTriggers[0].receivedAt > QUEUE_TTL_MS) {
    pendingTriggers.shift();
  }
};

/** Keep only the newest triggers; a stale backlog is dropped oldest first. */
const enqueue = (payload: ExtensionTaskTriggerPayload) => {
  pendingTriggers.push({ receivedAt: Date.now(), payload });
  while (pendingTriggers.length > QUEUE_LIMIT) {
    pendingTriggers.shift();
  }
};

/** One throwing page must not stop delivery to its siblings. */
const deliverTriggers = (
  subscribers: TriggerSubscription[],
  payload: ExtensionTaskTriggerPayload,
) => {
  for (const subscriber of subscribers) {
    try {
      subscriber.handler(payload);
    } catch {
      // A page handler is untrusted; swallow so other tabs still receive it.
    }
  }
};

const handleTrigger = (payload: ExtensionTaskTriggerPayload) => {
  pruneExpired();
  const matching = Array.from(triggerSubscriptions).filter((subscriber) =>
    matchesTrigger(payload, subscriber.pluginId, subscriber.tabId));
  if (matching.length === 0) {
    enqueue(payload);
    return;
  }
  // A trigger without a target tab belongs to one run, so exactly one frame
  // must execute it; broadcasting would run the page handler once per open tab
  // and make every later `completeEvent` call fail. Targeted triggers still go
  // to every matching subscription (normally one frame).
  deliverTriggers(payload.tabId === null ? matching.slice(0, 1) : matching, payload);
};

const handleStatusChange = (payload: ExtensionTaskStatusChangePayload) => {
  for (const subscriber of Array.from(statusSubscriptions)) {
    if (subscriber.pluginId !== payload.pluginId) {
      continue;
    }
    try {
      subscriber.handler(payload);
    } catch {
      // Same containment rule as triggers.
    }
  }
};

/**
 * Attach both window-wide listeners once. Concurrent callers share the same
 * promise; a failed attach is reset so a later mount can retry.
 */
export const ensureExtensionTaskTriggerListener = (): Promise<void> => {
  if (listenerReady) {
    return Promise.resolve();
  }
  if (listenPromise) {
    return listenPromise;
  }
  listenPromise = Promise.all([
    listen<unknown>(TRIGGER_EVENT, (event) => {
      const payload = readTriggerPayload(event.payload);
      if (payload) {
        handleTrigger(payload);
      }
    }),
    listen<unknown>(STATUS_EVENT, (event) => {
      const payload = readStatusPayload(event.payload);
      if (payload) {
        handleStatusChange(payload);
      }
    }),
  ])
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
 * Receive task triggers for one plugin tab. Queued triggers matching this tab
 * are drained first (oldest sequence first, deduplicated), then live triggers
 * flow until the returned unsubscribe function runs.
 */
export const subscribeExtensionTaskTriggers = (
  pluginId: string,
  tabId: string,
  handler: ExtensionTaskTriggerHandler,
): (() => void) => {
  // A frame may be the first thing to ask for the listener (for example after
  // a hot reload); failure is retried on the next mount/subscribe.
  void ensureExtensionTaskTriggerListener().catch(() => undefined);

  pruneExpired();
  const drained: ExtensionTaskTriggerPayload[] = [];
  for (let index = pendingTriggers.length - 1; index >= 0; index -= 1) {
    if (matchesTrigger(pendingTriggers[index].payload, pluginId, tabId)) {
      drained.push(pendingTriggers[index].payload);
      pendingTriggers.splice(index, 1);
    }
  }

  const subscription: TriggerSubscription = { pluginId, tabId, handler };
  triggerSubscriptions.add(subscription);

  drained.sort((left, right) => left.seq - right.seq);
  const deliveredSeqs = new Set<number>();
  for (const payload of drained) {
    if (deliveredSeqs.has(payload.seq)) {
      continue;
    }
    deliveredSeqs.add(payload.seq);
    deliverTriggers([subscription], payload);
  }

  return () => {
    triggerSubscriptions.delete(subscription);
  };
};

/**
 * Receive status changes for one plugin. Rust emits the owning `pluginId`, so
 * each frame only hears about its own plugin's tasks.
 */
export const subscribeExtensionTaskStatusChanges = (
  pluginId: string,
  handler: ExtensionTaskStatusChangeHandler,
): (() => void) => {
  void ensureExtensionTaskTriggerListener().catch(() => undefined);

  const subscription: StatusSubscription = { pluginId, handler };
  statusSubscriptions.add(subscription);
  return () => {
    statusSubscriptions.delete(subscription);
  };
};
