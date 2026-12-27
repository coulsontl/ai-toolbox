/**
 * Pure helpers for proxy-pool URL parsing and proxy-selection formatting.
 *
 * Zero React/Tauri runtime dependencies (type-only service import) so the
 * plain Node test runner can load this module directly.
 */

import type {
  ProxyProfile,
  ProxyProtocol,
  ProxySelection,
  ProxySelectionMode,
} from '../../../services/proxyPoolApi';

export interface ParsedProxyUrlInput {
  protocol: ProxyProtocol;
  host: string;
  port: number;
  username: string;
  password: string;
}

/** Canonical display order for proxy selection modes. */
export const ALL_PROXY_SELECTION_MODES: readonly ProxySelectionMode[] = [
  'inherit',
  'system',
  'direct',
  'profile',
];

/** Keep only the caller-allowed modes, preserving canonical order. */
export function selectProxySelectionModes(
  allowedModes?: readonly ProxySelectionMode[],
): ProxySelectionMode[] {
  if (!allowedModes) {
    return [...ALL_PROXY_SELECTION_MODES];
  }
  return ALL_PROXY_SELECTION_MODES.filter((mode) => allowedModes.includes(mode));
}

/** Enabled profiles, optionally narrowed to the allowed protocols. */
export function selectEnabledProxyProfiles(
  profiles: readonly ProxyProfile[],
  allowedProtocols?: readonly ProxyProtocol[],
): ProxyProfile[] {
  return profiles.filter(
    (profile) => profile.enabled
      && (!allowedProtocols || allowedProtocols.includes(profile.protocol)),
  );
}

const PROTOCOL_BY_SCHEME: Readonly<Record<string, ProxyProtocol>> = {
  http: 'http',
  https: 'https',
  socks5: 'socks5',
  socks5h: 'socks5',
};

const decodeUrlPart = (value: string): string => {
  try {
    return decodeURIComponent(value);
  } catch {
    return value;
  }
};

const parsePortText = (value: string): number | null => {
  if (!/^\d{1,5}$/.test(value)) {
    return null;
  }
  const port = Number(value);
  return port >= 1 && port <= 65535 ? port : null;
};

/**
 * Parse a pasted proxy URL into editable form fields.
 *
 * Accepts `http://`, `https://`, `socks5://`, `socks5h://` (normalized to
 * `socks5`), protocol-less `host:port`, bracketed IPv6 (`[::1]:7890`) and
 * optional `user:pass@` credentials. Returns `null` when the input cannot be
 * understood; username/password default to empty strings.
 */
export function parseProxyUrlInput(raw: string): ParsedProxyUrlInput | null {
  const trimmed = raw.trim();
  if (!trimmed) {
    return null;
  }

  let protocol: ProxyProtocol = 'http';
  let rest = trimmed;
  const schemeMatch = /^([a-zA-Z][a-zA-Z0-9+.-]*):\/\//.exec(trimmed);
  if (schemeMatch) {
    const mapped = PROTOCOL_BY_SCHEME[schemeMatch[1].toLowerCase()];
    if (!mapped) {
      return null;
    }
    protocol = mapped;
    rest = trimmed.slice(schemeMatch[0].length);
  }

  // Drop any trailing path, query or fragment — only the authority matters.
  const boundary = rest.search(/[/?#]/);
  if (boundary >= 0) {
    rest = rest.slice(0, boundary);
  }
  if (!rest) {
    return null;
  }

  let username = '';
  let password = '';
  const atIndex = rest.lastIndexOf('@');
  if (atIndex >= 0) {
    const userInfo = rest.slice(0, atIndex);
    rest = rest.slice(atIndex + 1);
    const separator = userInfo.indexOf(':');
    if (separator >= 0) {
      username = decodeUrlPart(userInfo.slice(0, separator));
      password = decodeUrlPart(userInfo.slice(separator + 1));
    } else {
      username = decodeUrlPart(userInfo);
    }
  }

  let host: string;
  let portText: string;
  if (rest.startsWith('[')) {
    const closing = rest.indexOf(']');
    if (closing < 0) {
      return null;
    }
    host = rest.slice(1, closing).trim();
    const remainder = rest.slice(closing + 1);
    if (!remainder.startsWith(':')) {
      return null;
    }
    portText = remainder.slice(1);
  } else {
    const colon = rest.lastIndexOf(':');
    if (colon <= 0) {
      return null;
    }
    host = rest.slice(0, colon).trim();
    portText = rest.slice(colon + 1);
    // Unbracketed IPv6 is ambiguous with the port separator.
    if (host.includes(':')) {
      return null;
    }
  }

  if (!host || /\s/.test(host) || /\s/.test(portText)) {
    return null;
  }
  const port = parsePortText(portText.trim());
  if (port === null) {
    return null;
  }

  return { protocol, host, port, username, password };
}

/** Render `host:port`, wrapping IPv6 literals in brackets. */
export function formatProxyAddress(profile: Pick<ProxyProfile, 'host' | 'port'>): string {
  const host = profile.host.trim();
  const bracketed = host.startsWith('[') && host.endsWith(']');
  const formattedHost = host.includes(':') && !bracketed ? `[${host}]` : host;
  return `${formattedHost}:${profile.port}`;
}

/**
 * Encode a proxy selection for the plugin login commands.
 *
 * `inherit`/missing returns `null` (backend falls back to channel/global).
 */
export function encodeLoginProxyOverride(
  selection: ProxySelection | null | undefined,
): string | null {
  if (!selection) {
    return null;
  }
  switch (selection.mode) {
    case 'direct':
      return 'direct';
    case 'system':
      return 'system';
    case 'profile': {
      const proxyId = selection.proxyId?.trim();
      return proxyId ? `profile:${proxyId}` : null;
    }
    case 'inherit':
    default:
      return null;
  }
}

export interface ProxySelectionBadgeLabels {
  inherit: string;
  system: string;
  direct: string;
  /** Template supporting `{{name}}` (and legacy `{name}`). */
  profile: string;
  /** Template supporting `{{name}}` (and legacy `{name}`); profile exists but is disabled. */
  profileDisabled: string;
  /** Template supporting `{{id}}` (and legacy `{id}`); referenced profile no longer exists. */
  profileMissing: string;
}

const applyBadgeTemplate = (template: string, variables: Record<string, string>): string =>
  template.replace(
    /\{\{\s*(name|id)\s*\}\}|\{\s*(name|id)\s*\}/g,
    (_match, doubleKey: string | undefined, singleKey: string | undefined) => {
      const key = doubleKey || singleKey;
      return key ? variables[key] ?? '' : '';
    },
  );

/**
 * Turn a `ProxySelection` into display text with graceful fallbacks for a
 * disabled or deleted referenced profile.
 */
export function formatProxySelectionBadge(
  selection: ProxySelection | null | undefined,
  profiles: readonly Pick<ProxyProfile, 'id' | 'name' | 'enabled'>[],
  labels: ProxySelectionBadgeLabels,
): string {
  if (!selection || selection.mode === 'inherit') {
    return labels.inherit;
  }
  if (selection.mode === 'system') {
    return labels.system;
  }
  if (selection.mode === 'direct') {
    return labels.direct;
  }
  if (selection.mode === 'profile') {
    const proxyId = selection.proxyId?.trim() ?? '';
    const found = proxyId ? profiles.find((profile) => profile.id === proxyId) : undefined;
    if (!found) {
      return applyBadgeTemplate(labels.profileMissing, { id: proxyId });
    }
    const displayName = found.name?.trim() || found.id;
    if (!found.enabled) {
      return applyBadgeTemplate(labels.profileDisabled, { name: displayName });
    }
    return applyBadgeTemplate(labels.profile, { name: displayName });
  }
  return labels.inherit;
}
