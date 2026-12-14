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
const copyViaExecCommand = (text: string): boolean => {
  if (typeof document === 'undefined' || !document.body) {
    return false;
  }
  const textarea = document.createElement('textarea');
  textarea.value = text;
  textarea.setAttribute('readonly', '');
  textarea.style.position = 'fixed';
  textarea.style.opacity = '0';
  document.body.appendChild(textarea);
  try {
    textarea.select();
    return typeof document.execCommand === 'function' && document.execCommand('copy');
  } catch {
    return false;
  } finally {
    document.body.removeChild(textarea);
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
    // Plain HTTP on a LAN IP has no async clipboard API; fall back to
    // execCommand('copy') so copy buttons keep working.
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
