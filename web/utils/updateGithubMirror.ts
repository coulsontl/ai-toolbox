/**
 * Shared presets and validation helpers for the app updater's GitHub mirror.
 *
 * Kept free of `@/` path aliases so Node's native test runner can import it
 * directly, matching `web/services/settingsApi.ts`.
 */

export const UPDATE_GITHUB_MIRROR_CUSTOM_VALUE = '__custom__';

export interface UpdateGithubMirrorPreset {
  value: string;
  label: string;
}

export const UPDATE_GITHUB_MIRROR_PRESETS: readonly UpdateGithubMirrorPreset[] = [
  { value: 'https://gh-proxy.com', label: 'gh-proxy.com' },
  { value: 'https://gh-proxy.org', label: 'gh-proxy.org' },
  { value: 'https://ghfast.top', label: 'ghfast.top' },
  { value: 'https://ghproxy.net', label: 'ghproxy.net' },
];

export type UpdateMirrorValidationError = 'insecureProtocol' | 'invalidUrl';

export type NormalizeUpdateMirrorResult =
  | { ok: true; value: string }
  | { ok: false; error: UpdateMirrorValidationError };

const isQueryPrefixMirror = (mirror: string): boolean =>
  mirror.includes('?') && mirror.endsWith('=');

/**
 * Normalize and validate a GitHub mirror base URL or template.
 *
 * Mirrors the Rust validator in `tauri/src/update.rs`:
 * - Empty input means direct GitHub.
 * - Missing scheme defaults to `https://`.
 * - Non-HTTPS schemes are rejected because release builds of
 *   `tauri-plugin-updater` enforce `https://`.
 */
export function normalizeUpdateGithubMirror(raw: string): NormalizeUpdateMirrorResult {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: true, value: '' };
  }

  const candidate = trimmed.includes('://') ? trimmed : `https://${trimmed}`;
  const validationTarget = candidate
    .replace(/\{encodedUrl\}/g, 'https://github.com/')
    .replace(/\{url\}/g, 'https://github.com/');

  let parsed: URL;
  try {
    parsed = new URL(validationTarget);
  } catch {
    return { ok: false, error: 'invalidUrl' };
  }

  if (parsed.protocol !== 'https:') {
    return { ok: false, error: 'insecureProtocol' };
  }

  if (!parsed.hostname) {
    return { ok: false, error: 'invalidUrl' };
  }

  if (
    candidate.includes('{url}') ||
    candidate.includes('{encodedUrl}') ||
    isQueryPrefixMirror(candidate)
  ) {
    return { ok: true, value: candidate };
  }

  return { ok: true, value: candidate.replace(/\/+$/, '') };
}

/**
 * Resolve the dropdown selection value for a stored mirror string:
 * `""` for direct GitHub, a preset value if it matches a built-in mirror,
 * or `UPDATE_GITHUB_MIRROR_CUSTOM_VALUE` for any other custom URL.
 */
export function resolveUpdateMirrorSelectValue(storedMirror: string): string {
  const trimmed = storedMirror.trim();
  if (!trimmed) {
    return '';
  }

  const normalized = trimmed.replace(/\/+$/, '');
  const matched = UPDATE_GITHUB_MIRROR_PRESETS.find((preset) => preset.value === normalized);
  return matched ? matched.value : UPDATE_GITHUB_MIRROR_CUSTOM_VALUE;
}
