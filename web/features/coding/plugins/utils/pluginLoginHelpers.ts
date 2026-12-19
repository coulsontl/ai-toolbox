/**
 * Login prompt helpers for PluginLoginModal.
 *
 * Zero `@/` aliases and zero JSON imports so the plain Node test runner can
 * load this module directly.
 */

/**
 * Only `select` prompts are guarded locally: text / password prompts may be
 * optional (the plugin's own `validate` decides), so empty input is sent
 * through unchanged.
 */
export function isSelectPromptMissing(promptType: string, promptValue: string): boolean {
  return promptType === 'select' && promptValue.trim() === '';
}

/**
 * `type: "oauth"` methods do not necessarily open a browser; PAT-only flows
 * return an empty URL. Only show the browser-authorization wait copy when the
 * plugin actually returned an authorization URL.
 */
export function hasAuthorizationUrl(authorizationUrl: string | null | undefined): boolean {
  return typeof authorizationUrl === 'string' && authorizationUrl.trim() !== '';
}
