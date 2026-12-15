/**
 * Post-write hint for processes holding the OpenCode config.
 *
 * OpenCode's background service and desktop app read the config once at startup
 * and keep serving from that snapshot. Every AI Toolbox path that rewrites the
 * OpenCode config therefore has to tell the user the change is not live yet,
 * and offer the one action that fixes it.
 *
 * The decisions live here as pure functions so the rules can be tested without
 * React or a backend.
 */

import type {
  OpenCodeConfigHolder,
  OpenCodeRuntimeRestartMode,
  OpenCodeRuntimeStatus,
} from '@/types/opencode';

/**
 * Whether a just-written config is being masked by a running holder.
 *
 * A failed or missing probe (`null`) is deliberately silent: the write itself
 * succeeded, and a probe failure is not evidence that the user's next OpenCode
 * launch will use stale settings.
 */
export const shouldPromptOpenCodeRuntimeRestart = (
  status: OpenCodeRuntimeStatus | null | undefined,
): boolean => status?.running === true;

/**
 * What the caller should do after a write, given the probe and the user's
 * configured mode.
 *
 * `off` stays silent even when a holder is running, and `auto` acts without a
 * notification. `null`/`undefined` status means the probe failed and yields
 * `none` in every mode — the write succeeded, and a failed probe is not
 * evidence of stale settings.
 */
export const resolveOpenCodeRuntimeRestartAction = (
  status: OpenCodeRuntimeStatus | null | undefined,
  mode: OpenCodeRuntimeRestartMode,
): 'none' | 'prompt' | 'auto' => {
  if (!shouldPromptOpenCodeRuntimeRestart(status)) {
    return 'none';
  }
  if (mode === 'off') {
    return 'none';
  }
  return mode === 'auto' ? 'auto' : 'prompt';
};

/**
 * Which holders to name in the prompt body.
 *
 * The wording has to be actionable, and the two holders are named separately
 * so the prompt stays honest about what the restart will touch.
 */
export const describeOpenCodeRuntimeHolders = (
  holders: OpenCodeConfigHolder[],
): { hasService: boolean; hasDesktopApp: boolean } => ({
  hasService: holders.includes('service'),
  hasDesktopApp: holders.includes('desktopApp'),
});
