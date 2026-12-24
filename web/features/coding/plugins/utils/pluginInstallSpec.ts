/**
 * Pure helpers for the plugin install modal: normalize what the reader typed
 * for the chosen source segment, and guess the starting segment for a
 * pre-filled install spec.
 *
 * Zero React, Tauri or alias imports so the module loads directly in Node
 * tests via `--experimental-strip-types`.
 */

export type PluginInstallSourceType = 'npm' | 'github' | 'local';

/**
 * Explicit source schemes that must be passed through untouched. The Git /
 * GitHub segment accepts any of these instead of forcing a `github:` prefix,
 * so monorepo specs such as `git+https://host/repo.git#main:subdir` and
 * self-hosted `git+http://` URLs keep working.
 */
const EXPLICIT_GIT_SOURCE_PREFIXES = [
  'github:',
  'gitlab:',
  'bitbucket:',
  'git+',
  'git://',
  'https://',
  'http://',
];

const WINDOWS_DRIVE_PATH = /^[a-zA-Z]:[\\/]/;
const LOCAL_PLUGIN_FILE_SUFFIX = /\.(?:middleware|gateway|hooks|agent)\.(?:mjs|cjs|js|mts|ts)$/i;
const SCRIPT_FILE_SUFFIX = /\.(?:mjs|cjs|js)$/i;

/** Whether a trimmed spec already starts with an explicit source scheme. */
export const hasExplicitGitSourcePrefix = (spec: string): boolean => {
  const value = spec.trim().toLowerCase();
  return EXPLICIT_GIT_SOURCE_PREFIXES.some((prefix) => value.startsWith(prefix));
};

const looksLikeLocalPluginPath = (value: string): boolean =>
  value.startsWith('file://')
  || value.startsWith('.')
  || value.startsWith('/')
  || value.startsWith('\\')
  || value.startsWith('~')
  || WINDOWS_DRIVE_PATH.test(value)
  || LOCAL_PLUGIN_FILE_SUFFIX.test(value)
  || (SCRIPT_FILE_SUFFIX.test(value) && /[\\/]/.test(value));

/**
 * Normalize the reader input for the selected source segment.
 *
 * The Git / GitHub segment only adds the `github:` shorthand prefix to bare
 * specs (`owner/repo`, `owner/repo#main`, `owner/repo#main:plugins/foo`,
 * `owner/repo#:plugins/foo`); anything that already names a source scheme is
 * returned trimmed but otherwise unchanged. npm and local specs are only
 * trimmed.
 */
export const normalizePluginInstallSpec = (
  sourceType: PluginInstallSourceType,
  rawSpec: string,
): string => {
  const value = rawSpec.trim();
  if (!value) {
    return '';
  }
  if (sourceType === 'github' && !hasExplicitGitSourcePrefix(value)) {
    return `github:${value}`;
  }
  return value;
};

/**
 * Pick the source segment for a pre-filled install spec: git schemes go to
 * Git / GitHub, local paths and middleware files to Local, everything else
 * (including empty input) falls back to npm.
 */
export const detectPluginInstallSourceType = (
  rawSpec: string,
): PluginInstallSourceType => {
  const value = rawSpec.trim();
  if (!value) {
    return 'npm';
  }
  if (hasExplicitGitSourcePrefix(value)) {
    return 'github';
  }
  if (looksLikeLocalPluginPath(value)) {
    return 'local';
  }
  return 'npm';
};
