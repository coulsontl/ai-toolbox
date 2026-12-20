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

interface CopyEventStub {
  clipboardData: {
    clearData: () => void;
    setData: (format: string, value: string) => void;
  } | null;
  stopPropagation: () => void;
  preventDefault: () => void;
}

interface DocumentStub {
  copyHandler: ((event: CopyEventStub) => void) | undefined;
  addCaptureArgs: Array<boolean | undefined>;
  removeCaptureArgs: Array<boolean | undefined>;
  setDataCalls: Array<{ format: string; value: string }>;
  clearDataCalls: number;
  stopPropagationCalls: number;
  preventDefaultCalls: number;
  execCommandCalls: number;
}

interface DocumentStubOptions {
  /** Whether execCommand('copy') dispatches a copy event to the handler. */
  dispatchCopyEvent?: boolean;
  /** Whether the dispatched copy event carries clipboardData. */
  withClipboardData?: boolean;
  execCommandResult?: boolean;
  execCommandThrows?: boolean;
}

function installDocumentStub(options: DocumentStubOptions = {}): DocumentStub {
  const {
    dispatchCopyEvent = true,
    withClipboardData = true,
    execCommandResult = true,
    execCommandThrows = false,
  } = options;
  const stub: DocumentStub = {
    copyHandler: undefined,
    addCaptureArgs: [],
    removeCaptureArgs: [],
    setDataCalls: [],
    clearDataCalls: 0,
    stopPropagationCalls: 0,
    preventDefaultCalls: 0,
    execCommandCalls: 0,
  };
  Object.defineProperty(globalThis, 'document', {
    value: {
      addEventListener: (
        type: string,
        handler: (event: CopyEventStub) => void,
        capture?: boolean,
      ) => {
        if (type !== 'copy') return;
        stub.addCaptureArgs.push(capture);
        stub.copyHandler = handler;
      },
      removeEventListener: (
        type: string,
        handler: (event: CopyEventStub) => void,
        capture?: boolean,
      ) => {
        if (type !== 'copy') return;
        stub.removeCaptureArgs.push(capture);
        if (handler === stub.copyHandler) {
          stub.copyHandler = undefined;
        }
      },
      execCommand: (command: string) => {
        stub.execCommandCalls += 1;
        if (command !== 'copy') return false;
        if (execCommandThrows) {
          throw new Error('execCommand failed');
        }
        if (!execCommandResult) return false;
        if (!dispatchCopyEvent || !stub.copyHandler) return true;
        // Browser behaviour: execCommand('copy') dispatches a copy event to the
        // registered listeners before returning.
        stub.copyHandler({
          clipboardData: withClipboardData
            ? {
                clearData: () => {
                  stub.clearDataCalls += 1;
                },
                setData: (format: string, value: string) => {
                  stub.setDataCalls.push({ format, value });
                },
              }
            : null,
          stopPropagation: () => {
            stub.stopPropagationCalls += 1;
          },
          preventDefault: () => {
            stub.preventDefaultCalls += 1;
          },
        });
        return true;
      },
    },
    configurable: true,
  });
  return stub;
}

function setDocumentUndefined(): void {
  Object.defineProperty(globalThis, 'document', {
    value: undefined,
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

test('web copy falls back to a copy event on plain HTTP pages', async () => {
  setWebRuntime({
    clipboard: {
      writeText: async () => {
        throw new Error('Clipboard API unavailable over HTTP');
      },
    },
  });
  const documentStub = installDocumentStub();

  await copyTextToClipboard('http-copy');
  assert.equal(documentStub.execCommandCalls, 1);
  assert.equal(documentStub.stopPropagationCalls, 1);
  assert.equal(documentStub.preventDefaultCalls, 1);
  assert.equal(documentStub.clearDataCalls, 1);
  assert.deepEqual(documentStub.setDataCalls, [{ format: 'text/plain', value: 'http-copy' }]);
  assert.deepEqual(documentStub.addCaptureArgs, [true]);
  assert.deepEqual(documentStub.removeCaptureArgs, [true]);
  assert.equal(documentStub.copyHandler, undefined);
});

test('web copy succeeds on plain HTTP when navigator.clipboard is undefined', async () => {
  setWebRuntime({});
  const documentStub = installDocumentStub();

  await copyTextToClipboard('http-no-clipboard-api');
  assert.equal(documentStub.execCommandCalls, 1);
  assert.equal(documentStub.stopPropagationCalls, 1);
  assert.equal(documentStub.preventDefaultCalls, 1);
  assert.equal(documentStub.clearDataCalls, 1);
  assert.deepEqual(documentStub.setDataCalls, [
    { format: 'text/plain', value: 'http-no-clipboard-api' },
  ]);
  assert.deepEqual(documentStub.addCaptureArgs, [true]);
  assert.deepEqual(documentStub.removeCaptureArgs, [true]);
  assert.equal(documentStub.copyHandler, undefined);
});

test('web copy rejects when execCommand succeeds without firing a copy event', async () => {
  setWebRuntime({
    clipboard: {
      writeText: async () => {
        throw new Error('Clipboard API unavailable over HTTP');
      },
    },
  });
  // Older/edge engines may report success while no copy event reached the
  // handler; that must not be treated as a successful copy.
  const documentStub = installDocumentStub({ dispatchCopyEvent: false });

  await assert.rejects(copyTextToClipboard('http-copy'), /Clipboard API unavailable over HTTP/);
  assert.equal(documentStub.execCommandCalls, 1);
  assert.equal(documentStub.copyHandler, undefined);
  assert.deepEqual(documentStub.addCaptureArgs, [true]);
  assert.deepEqual(documentStub.removeCaptureArgs, [true]);
});

test('web copy rejects when execCommand returns false and removes the listener', async () => {
  setWebRuntime({});
  const documentStub = installDocumentStub({ execCommandResult: false });

  await assert.rejects(copyTextToClipboard('http-copy'), /Copy failed/);
  assert.equal(documentStub.execCommandCalls, 1);
  assert.equal(documentStub.copyHandler, undefined);
  assert.equal(documentStub.setDataCalls.length, 0);
  assert.deepEqual(documentStub.addCaptureArgs, [true]);
  assert.deepEqual(documentStub.removeCaptureArgs, [true]);
});

test('web copy rejects when execCommand throws and removes the listener', async () => {
  setWebRuntime({});
  const documentStub = installDocumentStub({ execCommandThrows: true });

  await assert.rejects(copyTextToClipboard('http-copy'), /Copy failed/);
  assert.equal(documentStub.execCommandCalls, 1);
  assert.equal(documentStub.copyHandler, undefined);
  assert.deepEqual(documentStub.addCaptureArgs, [true]);
  assert.deepEqual(documentStub.removeCaptureArgs, [true]);
});

test('web copy rejects when the copy event has no clipboardData', async () => {
  setWebRuntime({});
  const documentStub = installDocumentStub({ withClipboardData: false });

  await assert.rejects(copyTextToClipboard('http-copy'), /Copy failed/);
  assert.equal(documentStub.execCommandCalls, 1);
  assert.equal(documentStub.stopPropagationCalls, 0);
  assert.equal(documentStub.preventDefaultCalls, 0);
  assert.equal(documentStub.clearDataCalls, 0);
  assert.equal(documentStub.setDataCalls.length, 0);
  assert.equal(documentStub.copyHandler, undefined);
  assert.deepEqual(documentStub.addCaptureArgs, [true]);
  assert.deepEqual(documentStub.removeCaptureArgs, [true]);
});

test('web copy rejects without an unexpected error when document is undefined', async () => {
  setWebRuntime({});
  setDocumentUndefined();

  await assert.rejects(copyTextToClipboard('http-copy'), /Copy failed/);
});

test('web copy rejects when document lacks event listener support', async () => {
  setWebRuntime({});
  let execCommandCalls = 0;
  Object.defineProperty(globalThis, 'document', {
    value: {
      execCommand: () => {
        execCommandCalls += 1;
        return true;
      },
    },
    configurable: true,
  });

  await assert.rejects(copyTextToClipboard('http-copy'), /Copy failed/);
  assert.equal(execCommandCalls, 0);
});

test('web read uses navigator.clipboard.readText', async () => {
  setWebRuntime({
    clipboard: {
      readText: async () => 'web-clipboard',
    },
  });

  assert.equal(await readClipboardText(), 'web-clipboard');
});
