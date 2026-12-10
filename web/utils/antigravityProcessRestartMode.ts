/**
 * Antigravity process restart mode.
 *
 * Antigravity reads credentials when a process starts: a running
 * `agy` / `agy acp` session and the desktop app keep serving the account and
 * config they loaded, and an old `agy` session can write its previous account
 * back into the system credential store when its token auto-renews.
 *
 * The decisions live here as pure functions so they can be tested without
 * React or a backend.
 */

export type AntigravityProcessRestartMode = 'prompt' | 'auto' | 'off';

/** Ask first; the behaviour before this setting existed. */
export const DEFAULT_ANTIGRAVITY_PROCESS_RESTART_MODE: AntigravityProcessRestartMode = 'prompt';

/** Persisted values that are not one of the three modes fall back to `prompt`. */
export function normalizeAntigravityProcessRestartMode(
  value: unknown,
): AntigravityProcessRestartMode {
  return value === 'prompt' || value === 'auto' || value === 'off'
    ? value
    : DEFAULT_ANTIGRAVITY_PROCESS_RESTART_MODE;
}

/**
 * What the caller should do after a config write or account switch, given the
 * live process probe and the user's configured mode.
 *
 * A failed or missing probe (`null`/`undefined`) and an idle pair both yield
 * `none`: there is nothing to stop or restart, and a probe failure is not
 * evidence of stale state. `off` stays silent even while old processes run.
 */
export function resolveAntigravityProcessRestartAction(
  status: { cliRunning: boolean; desktopRunning: boolean } | null | undefined,
  mode: AntigravityProcessRestartMode,
): 'none' | 'prompt' | 'auto' {
  if (!(status?.cliRunning || status?.desktopRunning) || mode === 'off') {
    return 'none';
  }
  return mode === 'auto' ? 'auto' : 'prompt';
}
