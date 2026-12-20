import { invoke } from '@tauri-apps/api/core';
import { isWebRuntime } from '../platform/runtimeCapabilities';

/**
 * System clipboard helpers for environments where the async Web Clipboard API
 * is unavailable or unreliable (issue #369).
 *
 * Monaco's context-menu paste has no native paste event to lean on, so it goes
 * through the service below; WSLg's WebKitGTK bridge rejects
 * `navigator.clipboard.readText()` entirely and WebView2 still fails it even
 * with the permission granted. The Tauri backend (arboard) talks to the OS
 * clipboard directly; the Web API remains the fallback for plain-browser dev.
 */
// Plain HTTP on a LAN IP has no async clipboard API; write the payload through
// a `copy` event listener and let execCommand('copy') only trigger the event.
// Do not use a temporary textarea: antd 6 modals lock focus inside the dialog
// (@rc-component/util `useLockFocus`), which steals focus back from
// `textarea.select()` and drops the selection, so execCommand copies empty
// text while still returning true.
// The handler stops propagation (like antd's copy util) so other copy listeners
// further down the event path (e.g. Monaco's textarea) cannot overwrite the
// payload after we set it.
const copyViaExecCommand = (text: string): boolean => {
  if (
    typeof document === 'undefined'
    || typeof document.addEventListener !== 'function'
    || typeof document.removeEventListener !== 'function'
  ) {
    return false;
  }
  let copied = false;
  const handleCopy = (event: ClipboardEvent) => {
    if (!event.clipboardData) {
      return;
    }
    event.stopPropagation();
    event.preventDefault();
    event.clipboardData.clearData();
    event.clipboardData.setData('text/plain', text);
    copied = true;
  };
  document.addEventListener('copy', handleCopy, true);
  try {
    return typeof document.execCommand === 'function'
      && document.execCommand('copy')
      && copied;
  } catch {
    return false;
  } finally {
    document.removeEventListener('copy', handleCopy, true);
  }
};

export const copyTextToClipboard = async (text: string): Promise<void> => {
  if (isWebRuntime()) {
    let webError: unknown = null;
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(text);
        return;
      }
    } catch (error) {
      webError = error;
    }
    // Plain HTTP on a LAN IP has no async clipboard API; fall back to the copy
    // event + execCommand('copy') so copy buttons keep working.
    if (copyViaExecCommand(text)) {
      return;
    }
    throw webError instanceof Error ? webError : new Error(String(webError ?? 'Copy failed'));
  }
  try {
    await invoke('copy_text_to_clipboard', { text });
    return;
  } catch (nativeError) {
    try {
      await navigator.clipboard.writeText(text);
    } catch (webError) {
      throw webError instanceof Error
        ? webError
        : (nativeError instanceof Error ? nativeError : new Error(String(webError ?? nativeError)));
    }
  }
};

export const readClipboardText = async (): Promise<string> => {
  if (isWebRuntime()) {
    if (!navigator.clipboard?.readText) {
      throw new Error('Clipboard read is unavailable in this browser');
    }
    return navigator.clipboard.readText();
  }
  try {
    return await invoke<string>('read_clipboard_text');
  } catch (nativeError) {
    try {
      return await navigator.clipboard.readText();
    } catch (webError) {
      throw webError instanceof Error
        ? webError
        : (nativeError instanceof Error ? nativeError : new Error(String(webError ?? nativeError)));
    }
  }
};
