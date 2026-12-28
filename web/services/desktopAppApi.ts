/**
 * Shared desktop app control API (Claude Desktop / Antigravity).
 *
 * Commands are registered by `coding::desktop_app` in both the desktop handler
 * and the headless RPC dispatcher.
 */

import { invoke } from '@tauri-apps/api/core';

export type DesktopAppId = 'claude_desktop' | 'antigravity';

export interface DesktopAppStatus {
  supported: boolean;
  installed: boolean;
  running: boolean;
}

export const getDesktopAppStatus = (
  appId: DesktopAppId,
): Promise<DesktopAppStatus> =>
  invoke<DesktopAppStatus>('get_desktop_app_status', { appId });

/** Gracefully quit the running app (if any) and launch it again. */
export const restartDesktopApp = (appId: DesktopAppId): Promise<void> =>
  invoke<void>('restart_desktop_app', { appId });
