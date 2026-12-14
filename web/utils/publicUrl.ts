/**
 * Helpers for rewriting locally-bound service URLs to the configured public
 * URL (`capabilities.publicUrl`) in Docker/server deployments.
 */

export const normalizePublicUrl = (publicUrl?: string | null): string => {
  const trimmed = (publicUrl ?? '').trim();
  if (!trimmed) return '';
  return trimmed.replace(/\/+$/, '');
};

const LOCAL_HOSTS = new Set(['localhost', '127.0.0.1', '0.0.0.0', '::1', '[::1]']);

export const isLocalServiceUrl = (value: string): boolean => {
  const trimmed = value.trim();
  if (!trimmed) return false;
  if (trimmed.startsWith('/')) return true;
  try {
    const parsed = new URL(trimmed);
    const host = parsed.hostname.toLowerCase().replace(/^\[|\]$/g, '');
    if (LOCAL_HOSTS.has(host) || host === '::1') return true;
    if (host.endsWith('.localhost')) return true;
    return false;
  } catch {
    return false;
  }
};

/**
 * Rewrite a localhost/relative service URL to sit under `publicUrl`.
 *
 * External URLs (provider endpoints, third-party APIs) are returned unchanged.
 * `publicUrl` may itself include a path prefix (reverse proxy sub-path);
 * the original path, query and hash are preserved.
 */
export const applyPublicUrl = (
  urlOrPath: string | null | undefined,
  publicUrl?: string | null,
): string => {
  const original = (urlOrPath ?? '').trim();
  if (!original) return '';
  const base = normalizePublicUrl(publicUrl);
  if (!base || !isLocalServiceUrl(original)) {
    return original;
  }

  let relativePath = '';
  if (original.startsWith('/')) {
    relativePath = original;
  } else {
    try {
      const parsed = new URL(original);
      const pathname = parsed.pathname === '/' ? '' : parsed.pathname;
      relativePath = `${pathname}${parsed.search}${parsed.hash}`;
    } catch {
      return original;
    }
  }
  if (relativePath && !relativePath.startsWith('/')) {
    relativePath = `/${relativePath}`;
  }
  // `base` is normalized without a trailing slash and may carry a sub-path.
  return `${base}${relativePath}`;
};

/** Build the externally reachable gateway origin for display. */
export const resolveGatewayDisplayOrigin = (
  status: { base_url?: string | null; listen_host?: string | null; listen_port?: number | null } | null | undefined,
  publicUrl?: string | null,
): string => {
  const raw = status?.base_url
    || (status?.listen_host && status?.listen_port
      ? `http://${status.listen_host}:${status.listen_port}`
      : '');
  if (!raw) return '';
  return applyPublicUrl(raw, publicUrl);
};
