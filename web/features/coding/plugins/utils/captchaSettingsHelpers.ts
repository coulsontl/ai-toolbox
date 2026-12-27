/**
 * Settings-level helpers for the CF auto-solve modal. Service-level validation
 * and draft serialization live in `captchaServiceHelpers.ts`; this module only
 * combines global switches / proxy selection with the ordered service drafts.
 * Zero React/Tauri runtime dependencies so plain Node tests load it directly.
 */

import type { ProxySelection } from '../../../../services/proxyPoolApi';
import type { CaptchaServiceDraft } from './captchaServiceHelpers';
import { buildServiceDraftFeedbackKey } from './captchaServiceHelpers';

export interface CaptchaSettingsFeedbackSnapshot {
  enabled: boolean;
  proxySelection: ProxySelection;
  services: readonly CaptchaServiceDraft[];
}

/** True when the global switch is on but no service can actually solve. */
export function isCaptchaEnabledWithoutService(
  enabled: boolean,
  services: readonly Pick<CaptchaServiceDraft, 'enabled'>[],
): boolean {
  return enabled && !services.some((service) => service.enabled);
}

/**
 * Stable key for the whole settings draft. A different key invalidates the
 * previous save error and any global feedback.
 */
export function buildCaptchaSettingsFeedbackKey(
  snapshot: CaptchaSettingsFeedbackSnapshot,
): string {
  return JSON.stringify([
    snapshot.enabled,
    snapshot.proxySelection.mode,
    snapshot.proxySelection.proxyId ?? null,
    snapshot.services.map(buildServiceDraftFeedbackKey),
  ]);
}
