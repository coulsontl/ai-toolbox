import type { RuntimeCapabilities } from '../platform/runtimeCapabilities';

/**
 * Desktop default `visible_tabs` mirrored from
 * `web/services/settingsApi.ts#defaultSettings.visible_tabs`.
 * Kept as a pure constant so this module can be imported by Node tests
 * without pulling in Tauri service modules.
 */
export const DESKTOP_DEFAULT_VISIBLE_TABS: readonly string[] = [
  'opencode',
  'claudecode',
  'claudedesktop',
  'codex',
  'grok',
  'geminicli',
  'zcode',
  'kimi',
  'openclaw',
  'pi',
  'oh_my_pi',
  'omo_native',
  'hermes',
  'dsh',
  'workbuddy',
  'codebuddy',
  'skills',
  'mcp',
  'gateway',
  'plugins',
  'image',
  'ssh',
  'wsl',
];

/** Docker/Server default view: server-relevant modules only. */
export const SERVER_DEFAULT_VISIBLE_TABS: readonly string[] = [
  'skills',
  'mcp',
  'gateway',
  'plugins',
  'image',
  'ssh',
];

export const isDesktopDefaultVisibleTabs = (visibleTabs: readonly string[]): boolean => {
  if (visibleTabs.length !== DESKTOP_DEFAULT_VISIBLE_TABS.length) {
    return false;
  }
  const current = new Set(visibleTabs);
  return DESKTOP_DEFAULT_VISIBLE_TABS.every((key) => current.has(key));
};

/**
 * Resolve the effective visible tabs for the current runtime.
 *
 * - Desktop (or any runtime without `defaultHideLocalCliTabs`) keeps the
 *   stored list untouched.
 * - Server mode hides local CLI tabs only when the persisted value is still the
 *   untouched desktop default list. As soon as the user customizes the list in
 *   Settings (including re-enabling CLI tabs), their explicit selection wins.
 */
export const resolveVisibleTabsForRuntime = (
  visibleTabs: readonly string[],
  capabilities: Pick<RuntimeCapabilities, 'defaultHideLocalCliTabs'>,
): string[] => {
  if (!capabilities.defaultHideLocalCliTabs) {
    return [...visibleTabs];
  }
  if (isDesktopDefaultVisibleTabs(visibleTabs)) {
    return [...SERVER_DEFAULT_VISIBLE_TABS];
  }
  return [...visibleTabs];
};
