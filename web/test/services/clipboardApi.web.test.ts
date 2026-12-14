import assert from 'node:assert/strict';
import test from 'node:test';

import { copyTextToClipboard, readClipboardText } from '../../services/clipboardApi';

const originalWindow = (globalThis as { window?: unknown }).window;
const originalNavigator = (globalThis as { navigator?: unknown }).navigator;
const originalDocument = (globalThis as { document?: unknown }).document;

function setWebRuntime(navigatorValue: unknown): void {
  // A browser window without Tauri internals is detected as the web runtime.
  (globalThis as { window?: unknown }).window = {};
  Object.defineProperty(globalThis, 'navigator', {
    value: navigatorValue,
    configurable: true,
  });
}

test.afterEach(() => {
  (globalThis as { window?: unknown }).window = originalWindow;
  Object.defineProperty(globalThis, 'navigator', {
    value: originalNavigator,
    configurable: true,
  });
  Object.defineProperty(globalThis, 'document', {
    value: originalDocument,
    configurable: true,
  });
});

test('web copy uses the async clipboard API without calling Tauri invoke', async () => {
  const written: string[] = [];
  setWebRuntime({
    clipboard: {
      writeText: async (text: string) => {
        written.push(text);
      },
    },
  });

  await copyTextToClipboard('web-copy');
  assert.deepEqual(written, ['web-copy']);
});

test('web copy falls back to execCommand on plain HTTP pages', async () => {
  const copiedValues: string[] = [];
  let execCommandCalls = 0;
  setWebRuntime({
    clipboard: {
      writeText: async () => {
        throw new Error('Clipboard API unavailable over HTTP');
      },
    },
  });
  const fakeTextarea = {
    value: '',
    style: {} as Record<string, string>,
    setAttribute: () => {},
    select: () => {},
  };
  Object.defineProperty(globalThis, 'document', {
    value: {
      body: {
        appendChild: () => {},
        removeChild: () => {},
      },
      createElement: () => fakeTextarea,
      execCommand: (command: string) => {
        execCommandCalls += 1;
        if (command === 'copy') {
          copiedValues.push(fakeTextarea.value);
          return true;
        }
        return false;
      },
    },
    configurable: true,
  });

  await copyTextToClipboard('http-copy');
  assert.equal(execCommandCalls, 1);
  assert.deepEqual(copiedValues, ['http-copy']);
});

test('web read uses navigator.clipboard.readText', async () => {
  setWebRuntime({
    clipboard: {
      readText: async () => 'web-clipboard',
    },
  });

  assert.equal(await readClipboardText(), 'web-clipboard');
});
