/**
 * Pure helpers for the CF auto-solve settings modal (API key validation and
 * draft feedback invalidation). Zero React/Tauri runtime dependencies so the
 * plain Node test runner can load this module directly.
 */

import type { ProxySelection } from '../../../../services/proxyPoolApi';

export interface CaptchaApiKeyValidationInput {
  enabled: boolean;
  hasSavedApiKey: boolean;
  apiKeyInput: string;
  clearSavedApiKey: boolean;
}

/**
 * An enabled CF solver needs a usable API key: either a newly typed key or a
 * saved key that the user has not asked to clear.
 */
export function isCaptchaApiKeyMissing(input: CaptchaApiKeyValidationInput): boolean {
  return input.enabled
    && !input.apiKeyInput.trim()
    && (!input.hasSavedApiKey || input.clearSavedApiKey);
}

export interface CaptchaDraftFeedbackSnapshot {
  enabled: boolean;
  baseUrl: string;
  apiKey: string;
  clearApiKey: boolean;
  timeoutSecs: number | null;
  proxySelection: ProxySelection;
}

/**
 * Stable key for the fields that affect test/save output. A different key
 * means any previously shown test result or save error is stale.
 */
export function buildCaptchaDraftFeedbackKey(snapshot: CaptchaDraftFeedbackSnapshot): string {
  return JSON.stringify([
    snapshot.enabled,
    snapshot.baseUrl,
    snapshot.apiKey,
    snapshot.clearApiKey,
    snapshot.timeoutSecs,
    snapshot.proxySelection.mode,
    snapshot.proxySelection.proxyId ?? null,
  ]);
}
