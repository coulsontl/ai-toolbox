import assert from 'node:assert/strict';
import test from 'node:test';

import {
  connectEventStream,
  disconnectEventStream,
  emit,
  listen,
  once,
  resetWebShimEventsForTests,
  TauriEvent,
  type Event,
} from '../../../platform/web-shim/event.ts';

class FakeEventSource {
  static instances: FakeEventSource[] = [];
  url: string;
  readyState = 1;
  closed = false;
  listeners = new Map<string, Set<(event: { data?: string }) => void>>();

  constructor(url: string) {
    this.url = url;
    FakeEventSource.instances.push(this);
  }

  addEventListener(name: string, handler: (event: { data?: string }) => void): void {
    let set = this.listeners.get(name);
    if (!set) {
      set = new Set();
      this.listeners.set(name, set);
    }
    set.add(handler);
  }

  emit(name: string, data: string): void {
    for (const handler of this.listeners.get(name) ?? []) {
      handler({ data });
    }
  }

  close(): void {
    this.closed = true;
    this.readyState = 2;
  }
}

const originalEventSource = (globalThis as { EventSource?: unknown }).EventSource;

test.beforeEach(() => {
  FakeEventSource.instances = [];
  (globalThis as { EventSource?: unknown }).EventSource = FakeEventSource;
  resetWebShimEventsForTests();
});

test.afterEach(() => {
  resetWebShimEventsForTests();
  (globalThis as { EventSource?: unknown }).EventSource = originalEventSource;
});

test('connectEventStream opens a single EventSource and fans out events by name', async () => {
  connectEventStream();
  connectEventStream();
  assert.equal(FakeEventSource.instances.length, 1);
  assert.equal(FakeEventSource.instances[0].url, '/_rpc/events');

  const received: Array<Event<{ value: number }>> = [];
  const other: unknown[] = [];
  const stopFirst = await listen<{ value: number }>('demo-event', (event) => received.push(event));
  const stopOther = await listen('other-event', (event) => other.push(event.payload));

  FakeEventSource.instances[0].emit('demo-event', JSON.stringify({ value: 1 }));
  FakeEventSource.instances[0].emit('other-event', JSON.stringify({ ok: true }));

  assert.equal(received.length, 1);
  assert.equal(received[0].payload.value, 1);
  assert.equal(received[0].event, 'demo-event');
  assert.deepEqual(other, [{ ok: true }]);

  stopFirst();
  stopOther();
  FakeEventSource.instances[0].emit('demo-event', JSON.stringify({ value: 2 }));
  assert.equal(received.length, 1);
});

test('once listeners fire only once and unlisten stops delivery', async () => {
  connectEventStream();
  const payloads: unknown[] = [];
  await once('single-event', (event) => payloads.push(event.payload));
  FakeEventSource.instances[0].emit('single-event', JSON.stringify('a'));
  FakeEventSource.instances[0].emit('single-event', JSON.stringify('b'));
  assert.deepEqual(payloads, ['a']);
});

test('disconnectEventStream closes the source and stops reconnecting', async () => {
  connectEventStream();
  const source = FakeEventSource.instances[0];
  disconnectEventStream();
  assert.equal(source.closed, true);
  connectEventStream();
  assert.equal(FakeEventSource.instances.length, 2);
});

test('emit delivers locally to registered listeners', async () => {
  const seen: unknown[] = [];
  const stop = await listen('local-event', (event) => seen.push(event.payload));
  await emit('local-event', { hello: 'world' });
  stop();
  assert.deepEqual(seen, [{ hello: 'world' }]);
});

test('TauriEvent exposes standard event names', () => {
  assert.equal(TauriEvent.WINDOW_RESIZED, 'tauri://resize');
});
