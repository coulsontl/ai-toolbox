/**
 * Pure helpers for the CF auto-solve outbound-proxy selector.
 *
 * Cloudflare clearance solving only accepts HTTP/HTTPS upstream proxies, so the
 * captcha modal offers `inherit | direct | profile` and filters the shared
 * proxy pool to enabled HTTP/HTTPS entries. Zero React/Tauri runtime
 * dependencies so the plain Node test runner can load this module directly.
 */

import type {
  ProxyProfile,
  ProxyProtocol,
  ProxySelection,
  ProxySelectionMode,
} from '../../../../services/proxyPoolApi';
import { selectEnabledProxyProfiles } from '../../../settings/utils/proxyPoolHelpers';

/** Modes the captcha modal can represent; `system` is rejected by the backend. */
export const CAPTCHA_PROXY_MODES: readonly ProxySelectionMode[] = ['inherit', 'direct', 'profile'];

/** The CF solver only supports HTTP/HTTPS proxies (SOCKS5 is not selectable). */
export const CAPTCHA_PROXY_PROTOCOLS: readonly ProxyProtocol[] = ['http', 'https'];

/** Enabled pool profiles usable by the CF solver (HTTP/HTTPS only). */
export function filterCaptchaProxyProfiles(
  profiles: readonly ProxyProfile[],
): ProxyProfile[] {
  return selectEnabledProxyProfiles(profiles, CAPTCHA_PROXY_PROTOCOLS);
}

/** Map legacy/unsupported modes onto the three the modal supports. */
export function normalizeCaptchaProxySelection(
  selection?: ProxySelection | null,
): ProxySelection {
  if (!selection || selection.mode === 'system') {
    return { mode: 'inherit', proxyId: null };
  }
  if (selection.mode === 'profile') {
    return { mode: 'profile', proxyId: selection.proxyId ?? null };
  }
  return { mode: selection.mode, proxyId: null };
}

/** `profile` requires an enabled HTTP/HTTPS profile from the current list. */
export function isCaptchaProxySelectionValid(
  selection: ProxySelection,
  availableProfiles: readonly Pick<ProxyProfile, 'id'>[],
): boolean {
  if (selection.mode === 'profile') {
    const proxyId = selection.proxyId?.trim() ?? '';
    return Boolean(proxyId) && availableProfiles.some((profile) => profile.id === proxyId);
  }
  return selection.mode === 'inherit' || selection.mode === 'direct';
}

/** Patch payload shape: no stale `proxyId` for inherit/direct. */
export function buildCaptchaProxyPatchSelection(selection: ProxySelection): ProxySelection {
  if (selection.mode === 'profile') {
    return { mode: 'profile', proxyId: selection.proxyId?.trim() || null };
  }
  return { mode: selection.mode, proxyId: null };
}
