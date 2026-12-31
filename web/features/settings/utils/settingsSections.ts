export const SETTINGS_SECTIONS = ['general', 'security', 'modules', 'agent', 'network', 'data', 'about'] as const;

export type SettingsSection = (typeof SETTINGS_SECTIONS)[number];

export const isSettingsSection = (value: string | null | undefined): value is SettingsSection =>
  typeof value === 'string' && (SETTINGS_SECTIONS as readonly string[]).includes(value);

/**
 * Sections visible for the given runtime. `security` (admin account and panel
 * access controls) only exists in the Docker/server panel; the desktop app has
 * no server-side admin account or panel entry protections.
 */
export const getVisibleSettingsSections = (
  runtimeMode: 'desktop' | 'server' | string,
): SettingsSection[] => {
  if (runtimeMode === 'server') {
    return [...SETTINGS_SECTIONS];
  }
  return SETTINGS_SECTIONS.filter((section) => section !== 'security');
};

/**
 * Resolve the `?section=` query value against the current runtime. Unknown
 * sections and sections hidden in this runtime fall back to `general`, so a
 * desktop deep link to `?section=security` never renders an empty page.
 */
export const resolveSettingsSection = (
  requestedSection: string | null | undefined,
  runtimeMode: 'desktop' | 'server' | string,
): SettingsSection => {
  if (!isSettingsSection(requestedSection)) {
    return 'general';
  }
  return getVisibleSettingsSections(runtimeMode).includes(requestedSection)
    ? requestedSection
    : 'general';
};
