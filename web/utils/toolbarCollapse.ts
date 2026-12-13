/**
 * Pure helpers for the top toolbar's right-side "collapsed" group.
 *
 * The right-side entries render in a fixed order (see `getRightToolbarOrder`),
 * and users may mark any visible entry as collapsed. Collapsed entries stay in
 * a hidden group that expands leftward on demand.
 */

/** Every known right-side entry, including platform-specific ones. */
const ALL_RIGHT_TOOLBAR_KEYS = [
  'ssh',
  'wsl',
  'skills',
  'mcp',
  'miniBrowser',
  'gateway',
  'plugins',
  'image',
] as const;

/** Right-side entries in the exact order `MainLayout` renders them. */
export const getRightToolbarOrder = (isWindows: boolean): string[] => [
  'ssh',
  ...(isWindows ? ['wsl'] : []),
  'skills',
  'mcp',
  'miniBrowser',
  'gateway',
  'plugins',
  'image',
];

/**
 * Resolve the persisted right-side order against the current platform.
 *
 * Saved keys that belong to this platform keep their relative order; anything
 * missing (never reordered, a newly added module, or the other platform's WSL
 * entry) is appended in default order. An empty saved order is therefore
 * exactly the default order.
 */
export const resolveRightToolbarOrder = (
  isWindows: boolean,
  savedOrder: readonly string[] = [],
): string[] => {
  const defaultOrder = getRightToolbarOrder(isWindows);
  const defaultKeySet = new Set(defaultOrder);
  const resolved: string[] = [];
  const seen = new Set<string>();

  for (const key of savedOrder) {
    if (!defaultKeySet.has(key) || seen.has(key)) {
      continue;
    }
    seen.add(key);
    resolved.push(key);
  }

  for (const key of defaultOrder) {
    if (seen.has(key)) {
      continue;
    }
    seen.add(key);
    resolved.push(key);
  }

  return resolved;
};

/**
 * Persist a new right-side order without dropping known keys that belong to
 * another platform (e.g. `wsl` saved on Windows while reordering on macOS).
 */
export const mergeRightToolbarOrder = (
  nextOrder: readonly string[],
  previousSavedOrder: readonly string[],
  isWindows: boolean,
): string[] => {
  const platformKeySet = new Set(getRightToolbarOrder(isWindows));
  const knownKeySet = new Set<string>(ALL_RIGHT_TOOLBAR_KEYS);
  const merged: string[] = [];
  const seen = new Set<string>();

  for (const key of nextOrder) {
    if (seen.has(key)) {
      continue;
    }
    seen.add(key);
    merged.push(key);
  }

  for (const key of previousSavedOrder) {
    if (platformKeySet.has(key) || !knownKeySet.has(key) || seen.has(key)) {
      continue;
    }
    seen.add(key);
    merged.push(key);
  }

  return merged;
};

/**
 * Split renderable entries into the collapsed group and the always-pinned
 * group while preserving each group's original relative order.
 */
export const partitionRightToolbarItems = <T extends { key: string }>(
  items: readonly T[],
  collapsedKeys: readonly string[],
): { collapsed: T[]; pinned: T[] } => {
  const collapsedKeySet = new Set(collapsedKeys);
  const collapsed: T[] = [];
  const pinned: T[] = [];

  for (const item of items) {
    if (collapsedKeySet.has(item.key)) {
      collapsed.push(item);
    } else {
      pinned.push(item);
    }
  }

  return { collapsed, pinned };
};

/** Add `key` to the collapsed list, or remove it when already present. */
export const toggleCollapsedTab = (collapsedKeys: readonly string[], key: string): string[] => {
  if (collapsedKeys.includes(key)) {
    return collapsedKeys.filter((collapsedKey) => collapsedKey !== key);
  }
  return [...collapsedKeys, key];
};

/** Remove `key` from the collapsed list; unknown keys are ignored. */
export const removeCollapsedTab = (collapsedKeys: readonly string[], key: string): string[] =>
  collapsedKeys.filter((collapsedKey) => collapsedKey !== key);
