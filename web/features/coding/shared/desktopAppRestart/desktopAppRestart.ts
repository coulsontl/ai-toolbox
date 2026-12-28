/**
 * Pure decisions for desktop app restart prompts.
 *
 * Kept free of React and Tauri imports so the rules can be covered by
 * `node --test` without a browser or backend.
 */

export interface DesktopAppStatusLike {
  supported?: boolean;
  installed?: boolean;
  running?: boolean;
}

export type ClaudeDesktopRestartMode = 'prompt' | 'auto' | 'off';

/** Ask first; the behaviour before this setting existed. */
export const DEFAULT_CLAUDE_DESKTOP_RESTART_MODE: ClaudeDesktopRestartMode = 'prompt';

/** Persisted values that are not one of the three modes fall back to `prompt`. */
export function normalizeClaudeDesktopRestartMode(
  value: unknown,
): ClaudeDesktopRestartMode {
  return value === 'prompt' || value === 'auto' || value === 'off'
    ? value
    : DEFAULT_CLAUDE_DESKTOP_RESTART_MODE;
}

/** Offer a "restart <app>" action after a config rewrite when it is installed. */
export const shouldOfferDesktopAppRestart = (
  status: DesktopAppStatusLike | null | undefined,
): boolean => status?.supported === true && status.installed === true;

/**
 * What the caller should do after a config write, given the live status probe
 * and the user's configured mode.
 *
 * Only a running app holds the previous config: a closed app is neither
 * launched nor shown a restart prompt. `off` stays silent in every state.
 */
export const resolveDesktopAppRestartAction = (
  status: DesktopAppStatusLike | null | undefined,
  mode: ClaudeDesktopRestartMode,
): 'none' | 'prompt' | 'auto' => {
  if (mode === 'off') {
    return 'none';
  }
  if (!status?.supported || !status.installed || !status.running) {
    return 'none';
  }
  return mode === 'auto' ? 'auto' : 'prompt';
};

/**
 * A manual restart asks for confirmation only while the app is running; a
 * closed app is simply launched, with no conversation to interrupt.
 */
export const shouldConfirmDesktopAppRestart = (
  status: Pick<DesktopAppStatusLike, 'running'> | null | undefined,
): boolean => status?.running === true;
