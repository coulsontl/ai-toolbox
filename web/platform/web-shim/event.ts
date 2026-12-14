/**
 * Web shim for `@tauri-apps/api/event`.
 *
 * A single `EventSource('/_rpc/events')` feeds all `listen` handlers by event
 * name. The stream starts after panel login and is torn down on logout; on
 * connection errors the browser reconnects automatically, and we also retry
 * with a bounded backoff if the EventSource enters CLOSED.
 */
export type UnlistenFn = () => void;

export const TauriEvent = {
  WINDOW_RESIZED: 'tauri://resize',
  WINDOW_MOVED: 'tauri://move',
  WINDOW_CLOSE_REQUESTED: 'tauri://close-requested',
  WINDOW_DESTROYED: 'tauri://destroyed',
  WINDOW_FOCUS: 'tauri://focus',
  WINDOW_BLUR: 'tauri://blur',
  WINDOW_SCALE_FACTOR_CHANGED: 'tauri://scale-change',
  WINDOW_THEME_CHANGED: 'tauri://theme-changed',
  WINDOW_CREATED: 'tauri://window-created',
  WEBVIEW_BLUR: 'tauri://webview-blur',
  WEBVIEW_FOCUS: 'tauri://webview-focus',
  DRAG_ENTER: 'tauri://drag-enter',
  DRAG_OVER: 'tauri://drag-over',
  DRAG_DROP: 'tauri://drag-drop',
  DRAG_LEAVE: 'tauri://drag-leave',
} as const;
export type TauriEvent = (typeof TauriEvent)[keyof typeof TauriEvent];

export interface Event<T> {
  event: string;
  id: number;
  payload: T;
}

export type EventCallback<T> = (event: Event<T>) => void;
export interface Options {
  target?: string;
}
export type EventName = string;

interface ListenerRecord {
  eventId: number;
  event: string;
  handler: EventCallback<unknown>;
  once: boolean;
}

let eventSource: EventSource | null = null;
let eventSourceWanted = false;
let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
let reconnectAttempts = 0;
let nextEventId = 1;
const listeners = new Map<string, Set<ListenerRecord>>();
const attachedStreamEvents = new Set<string>();
let activeSourceHandler: ((event: MessageEvent) => void) | null = null;
const activeSourceEvents = new Map<string, (event: MessageEvent) => void>();

const createEventSource = (): EventSource => {
  // Use the global constructor so tests can stub it.
  return new EventSource('/_rpc/events', { withCredentials: true });
};

const dispatchPayload = (eventName: string, payload: unknown): void => {
  const records = listeners.get(eventName);
  if (!records || records.size === 0) {
    return;
  }
  const snapshot = Array.from(records);
  for (const record of snapshot) {
    if (record.once) {
      records.delete(record);
    }
  }
  for (const record of snapshot) {
    try {
      record.handler({ event: eventName, id: record.eventId, payload });
    } catch (error) {
      console.error('Event handler failed:', error);
    }
  }
};

const attachStreamEvent = (source: EventSource, eventName: string): void => {
  if (attachedStreamEvents.has(eventName)) return;
  attachedStreamEvents.add(eventName);
  const handler = (event: MessageEvent) => {
    let payload: unknown = undefined;
    try {
      payload = typeof event.data === 'string' && event.data.length > 0
        ? JSON.parse(event.data)
        : undefined;
    } catch {
      payload = event.data;
    }
    dispatchPayload(eventName, payload);
  };
  activeSourceEvents.set(eventName, handler);
  source.addEventListener(eventName, handler as EventListener);
};

const scheduleReconnect = (): void => {
  if (!eventSourceWanted || reconnectTimer || typeof setTimeout === 'undefined') {
    return;
  }
  const delay = Math.min(1000 * 2 ** Math.min(reconnectAttempts, 4), 15000);
  reconnectAttempts += 1;
  reconnectTimer = setTimeout(() => {
    reconnectTimer = null;
    if (eventSourceWanted) {
      openEventSource();
    }
  }, delay);
};

const openEventSource = (): void => {
  if (typeof EventSource === 'undefined') {
    return;
  }
  if (eventSource) {
    try {
      eventSource.close();
    } catch {
      // ignore
    }
    eventSource = null;
  }
  const source = createEventSource();
  eventSource = source;
  attachedStreamEvents.clear();
  activeSourceEvents.clear();

  activeSourceHandler = () => {
    reconnectAttempts = 0;
  };
  source.addEventListener('open', activeSourceHandler as EventListener);
  source.addEventListener('error', () => {
    if (!eventSourceWanted) return;
    if (source.readyState === 2) {
      scheduleReconnect();
    }
  });

  for (const eventName of listeners.keys()) {
    attachStreamEvent(source, eventName);
  }
};

export const connectEventStream = (): void => {
  eventSourceWanted = true;
  reconnectAttempts = 0;
  if (typeof EventSource === 'undefined') {
    return;
  }
  if (eventSource && eventSource.readyState !== 2) {
    return;
  }
  openEventSource();
};

export const disconnectEventStream = (): void => {
  eventSourceWanted = false;
  if (reconnectTimer) {
    clearTimeout(reconnectTimer);
    reconnectTimer = null;
  }
  if (eventSource) {
    try {
      eventSource.close();
    } catch {
      // ignore
    }
    eventSource = null;
  }
  attachedStreamEvents.clear();
  activeSourceEvents.clear();
  activeSourceHandler = null;
  reconnectAttempts = 0;
};

export const isEventStreamConnected = (): boolean => eventSourceWanted;

export const listen = async <T>(
  event: EventName,
  handler: EventCallback<T>,
  _options?: Options,
): Promise<UnlistenFn> => {
  const record: ListenerRecord = {
    eventId: nextEventId++,
    event,
    handler: handler as EventCallback<unknown>,
    once: false,
  };
  let records = listeners.get(event);
  if (!records) {
    records = new Set();
    listeners.set(event, records);
  }
  records.add(record);
  if (eventSource && !attachedStreamEvents.has(event)) {
    attachStreamEvent(eventSource, event);
  }
  return () => {
    const set = listeners.get(event);
    if (!set) return;
    set.delete(record);
    if (set.size === 0) {
      listeners.delete(event);
    }
  };
};

export const once = async <T>(
  event: EventName,
  handler: EventCallback<T>,
  _options?: Options,
): Promise<UnlistenFn> => {
  const record: ListenerRecord = {
    eventId: nextEventId++,
    event,
    handler: handler as EventCallback<unknown>,
    once: true,
  };
  let records = listeners.get(event);
  if (!records) {
    records = new Set();
    listeners.set(event, records);
  }
  records.add(record);
  if (eventSource && !attachedStreamEvents.has(event)) {
    attachStreamEvent(eventSource, event);
  }
  return () => {
    listeners.get(event)?.delete(record);
  };
};

export const emit = async <T>(event: EventName, payload?: T): Promise<void> => {
  // Events are delivered from the server SSE stream. Emitting locally mirrors
  // frontend-driven custom events without a backend hop.
  dispatchPayload(event, payload);
};

export const emitTo = async <T>(
  _target: string,
  event: EventName,
  payload?: T,
): Promise<void> => {
  dispatchPayload(event, payload);
};

export const resetWebShimEventsForTests = (): void => {
  disconnectEventStream();
  listeners.clear();
  nextEventId = 1;
  activeSourceEvents.clear();
  activeSourceHandler = null;
};
