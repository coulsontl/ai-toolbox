/**
 * Pure helpers for the CF auto-solve connection-proxy selector.
 *
 * The proxy selected here is only used locally when connecting to the solving
 * service URL; it never overrides a task's own network proxy and is not sent
 * to the solving service. It supports the same modes and protocols as task
 * proxies (`inherit | system | direct | profile` over HTTP / HTTPS / SOCKS5).
 * Zero React/Tauri runtime dependencies so the plain Node test runner can load
 * this module directly.
 */

import type {
  ProxyProfile,
  ProxyProtocol,
  ProxySelection,
  ProxySelectionMode,
} from '../../../../services/proxyPoolApi';
import { selectEnabledProxyProfiles } from '../../../settings/utils/proxyPoolHelpers';

/** Modes the captcha modal can represent, matching task proxy selection. */
export const CAPTCHA_PROXY_MODES: readonly ProxySelectionMode[] = [
  'inherit',
  'system',
  'direct',
  'profile',
];

/** Every pool proxy protocol can be used to connect to the solving service URL. */
export const CAPTCHA_PROXY_PROTOCOLS: readonly ProxyProtocol[] = ['http', 'https', 'socks5'];

/** Enabled pool profiles usable as the CF solver connection proxy. */
export function filterCaptchaProxyProfiles(
  profiles: readonly ProxyProfile[],
): ProxyProfile[] {
  return selectEnabledProxyProfiles(profiles, CAPTCHA_PROXY_PROTOCOLS);
}

/** Keep supported modes and drop stale `proxyId` values outside `profile` mode. */
export function normalizeCaptchaProxySelection(
  selection?: ProxySelection | null,
): ProxySelection {
  if (!selection) {
    return { mode: 'inherit', proxyId: null };
  }
  if (selection.mode === 'profile') {
    return { mode: 'profile', proxyId: selection.proxyId ?? null };
  }
  return { mode: selection.mode, proxyId: null };
}

/** `profile` requires an enabled profile from the current list. */
export function isCaptchaProxySelectionValid(
  selection: ProxySelection,
  availableProfiles: readonly Pick<ProxyProfile, 'id'>[],
): boolean {
  if (selection.mode === 'profile') {
    const proxyId = selection.proxyId?.trim() ?? '';
    return Boolean(proxyId) && availableProfiles.some((profile) => profile.id === proxyId);
  }
  return selection.mode === 'inherit'
    || selection.mode === 'system'
    || selection.mode === 'direct';
}

/** Patch payload shape: no stale `proxyId` outside `profile` mode. */
export function buildCaptchaProxyPatchSelection(selection: ProxySelection): ProxySelection {
  if (selection.mode === 'profile') {
    return { mode: 'profile', proxyId: selection.proxyId?.trim() || null };
  }
  return { mode: selection.mode, proxyId: null };
}
