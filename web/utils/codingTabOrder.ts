export const PLUGIN_AGENT_TAB_PREFIX = 'agent:';
export const PLUGIN_CUSTOM_TAB_PREFIX = 'tab:';
export const PLUGIN_PAGE_TAB_PREFIX = 'page:';

/**
 * Stable top-bar key of one plugin custom workbench tab. Both ids are
 * percent-encoded so the key stays safe inside the `data-node-key` CSS
 * attribute selector rc-tabs uses to measure tab offsets; a raw Windows
 * local-path plugin id (`\\?\D:\...`) otherwise breaks that selector and the
 * indicator falls back to the previous tab's position.
 */
export const buildPluginCustomTabKey = (pluginId: string, tabId: string): string =>
  `${PLUGIN_CUSTOM_TAB_PREFIX}${encodeURIComponent(pluginId)}:${encodeURIComponent(tabId)}`;

export const isPluginAgentTabKey = (key: string): boolean =>
  key.startsWith(PLUGIN_AGENT_TAB_PREFIX);

export const isPluginCustomTabKey = (key: string): boolean =>
  key.startsWith(PLUGIN_CUSTOM_TAB_PREFIX);

/**
 * Stable top-bar key of one plugin page shown via the page's own "show in top
 * bar" switch. Ids are percent-encoded so a Windows local-path plugin id never
 * breaks the rc-tabs `data-node-key` CSS selector used to measure tab offsets.
 */
export const buildPluginPageTabKey = (pluginId: string, pageId: string): string =>
  `${PLUGIN_PAGE_TAB_PREFIX}${encodeURIComponent(pluginId)}:${encodeURIComponent(pageId)}`;

export const isPluginPageTabKey = (key: string): boolean =>
  key.startsWith(PLUGIN_PAGE_TAB_PREFIX);

/**
 * All three prefixes are runtime-declared plugin tabs: CLI agent tabs
 * (`agent:*`), custom workbench tabs (`tab:*`) and pinned plugin pages
 * (`page:*`). They share ordering and slot-preservation semantics: their
 * package owns visibility/activation, and `visibleTabs` owns their position.
 */
export const isPluginDynamicTabKey = (key: string): boolean =>
  isPluginAgentTabKey(key) || isPluginCustomTabKey(key) || isPluginPageTabKey(key);

/**
 * Resolve the ordered coding sub-tabs shown in the top header.
 *
 * - Built-in tabs are gated and ordered by `visibleTabs`.
 * - Plugin dynamic tabs (`agent:*`, `tab:*` and `page:*`) are gated by
 *   runtime state (managed in Plugins / the plugin page itself), positioned by
 *   `visibleTabs` when present, and appended at the end otherwise.
 */
export const resolveOrderedCodingSubTabs = <T extends { key: string }>(
  builtinSubTabs: readonly T[],
  pluginTabs: readonly T[],
  visibleTabs: readonly string[],
): T[] => {
  const builtinMap = new Map<string, T>();
  for (const tab of builtinSubTabs) {
    builtinMap.set(tab.key, tab);
  }
  const pluginMap = new Map<string, T>();
  for (const tab of pluginTabs) {
    pluginMap.set(tab.key, tab);
  }

  const ordered: T[] = [];
  const seen = new Set<string>();

  for (const key of visibleTabs) {
    if (seen.has(key)) {
      continue;
    }
    const tab = builtinMap.get(key) ?? pluginMap.get(key);
    if (!tab) {
      continue;
    }
    seen.add(key);
    ordered.push(tab);
  }

  for (const tab of pluginTabs) {
    if (seen.has(tab.key)) {
      continue;
    }
    seen.add(tab.key);
    ordered.push(tab);
  }

  return ordered;
};

/**
 * Build the full coding tab list rendered in Settings -> Module Visibility.
 *
 * Includes all built-in coding tabs (visible and hidden) plus every currently
 * active plugin tab (`agent:*` CLI agents and `tab:*` custom workbench tabs).
 * Keeps `previousOrder` intact whenever it already matches the visible
 * sequence and active tab set so toggling a tab or moving a hidden chip does
 * not jump unrelated chips around.
 */
export const buildCodingTabOrder = (
  builtinTabKeys: readonly string[],
  activePluginTabKeys: readonly string[],
  visibleTabs: readonly string[],
  previousOrder?: readonly string[],
): string[] => {
  const builtinSet = new Set(builtinTabKeys);
  const activePluginSet = new Set(activePluginTabKeys);

  const visibleSequence: string[] = [];
  const visibleSequenceSet = new Set<string>();

  for (const key of visibleTabs) {
    if (visibleSequenceSet.has(key)) {
      continue;
    }
    if (builtinSet.has(key) || activePluginSet.has(key)) {
      visibleSequenceSet.add(key);
      visibleSequence.push(key);
    }
  }

  for (const key of activePluginTabKeys) {
    if (visibleSequenceSet.has(key)) {
      continue;
    }
    visibleSequenceSet.add(key);
    visibleSequence.push(key);
  }

  if (previousOrder) {
    const expectedSize = builtinSet.size + activePluginSet.size;
    const prevUnique = new Set(previousOrder);
    const hasExactMembers =
      previousOrder.length === expectedSize
      && prevUnique.size === expectedSize
      && previousOrder.every((key) => builtinSet.has(key) || activePluginSet.has(key));

    if (hasExactMembers) {
      const prevVisibleSubsequence = previousOrder.filter((key) => visibleSequenceSet.has(key));
      const sameVisibleOrder =
        prevVisibleSubsequence.length === visibleSequence.length
        && prevVisibleSubsequence.every((key, idx) => key === visibleSequence[idx]);
      if (sameVisibleOrder) {
        return [...previousOrder];
      }
    }
  }

  const refBuiltinOrder: string[] = [];
  const refSeen = new Set<string>();
  if (previousOrder) {
    for (const key of previousOrder) {
      if (builtinSet.has(key) && !refSeen.has(key)) {
        refSeen.add(key);
        refBuiltinOrder.push(key);
      }
    }
  }
  for (const key of builtinTabKeys) {
    if (!refSeen.has(key)) {
      refSeen.add(key);
      refBuiltinOrder.push(key);
    }
  }

  const builtinRank = new Map<string, number>();
  refBuiltinOrder.forEach((key, index) => {
    builtinRank.set(key, index);
  });

  const result = [...visibleSequence];
  for (const key of refBuiltinOrder) {
    if (visibleSequenceSet.has(key)) {
      continue;
    }
    const targetRank = builtinRank.get(key) ?? Number.MAX_SAFE_INTEGER;
    let insertAt = result.length;
    for (let i = 0; i < result.length; i++) {
      const candidateRank = builtinRank.get(result[i]);
      if (candidateRank !== undefined && candidateRank > targetRank) {
        insertAt = i;
        break;
      }
    }
    result.splice(insertAt, 0, key);
  }

  return result;
};

const preserveInactivePluginSlots = (
  nextVisibleCoding: readonly string[],
  previousVisibleTabs: readonly string[],
  activePluginSet: ReadonlySet<string>,
): string[] => {
  const result = [...nextVisibleCoding];
  const resultSet = new Set(result);

  for (let i = 0; i < previousVisibleTabs.length; i++) {
    const key = previousVisibleTabs[i];
    if (!isPluginDynamicTabKey(key) || activePluginSet.has(key) || resultSet.has(key)) {
      continue;
    }
    let insertAt = result.length;
    for (let j = i + 1; j < previousVisibleTabs.length; j++) {
      const anchorIndex = result.indexOf(previousVisibleTabs[j]);
      if (anchorIndex !== -1) {
        insertAt = anchorIndex;
        break;
      }
    }
    result.splice(insertAt, 0, key);
    resultSet.add(key);
  }

  return result;
};

const collectNonCodingTabs = (
  previousVisibleTabs: readonly string[],
  builtinSet: ReadonlySet<string>,
  otherTabKeys: readonly string[],
): string[] => {
  const prevVisibleSet = new Set(previousVisibleTabs);
  const visibleOther = otherTabKeys.filter((key) => prevVisibleSet.has(key));
  const otherSeen = new Set(visibleOther);

  // Preserve non-coding keys not listed on the current OS (e.g. `wsl` on macOS/Linux)
  for (const key of previousVisibleTabs) {
    if (builtinSet.has(key) || isPluginDynamicTabKey(key) || otherSeen.has(key)) {
      continue;
    }
    otherSeen.add(key);
    visibleOther.push(key);
  }

  return visibleOther;
};

/**
 * Rebuild `visibleTabs` after dragging chips in Settings -> Module Visibility.
 * Persists the new relative order of every visible built-in tab and every active
 * plugin tab (`agent:*`, `tab:*` and `page:*`) while keeping any temporarily
 * disabled plugin tab slots.
 */
export const rebuildVisibleTabsAfterCodingReorder = (
  newCodingOrder: readonly string[],
  previousVisibleTabs: readonly string[],
  builtinTabKeys: readonly string[],
  activePluginTabKeys: readonly string[],
  otherTabKeys: readonly string[],
): string[] => {
  const builtinSet = new Set(builtinTabKeys);
  const activePluginSet = new Set(activePluginTabKeys);
  const prevVisibleSet = new Set(previousVisibleTabs);

  const visibleCoding = newCodingOrder.filter(
    (key) => activePluginSet.has(key) || (builtinSet.has(key) && prevVisibleSet.has(key)),
  );
  const codingWithSlots = preserveInactivePluginSlots(
    visibleCoding,
    previousVisibleTabs,
    activePluginSet,
  );
  const visibleOther = collectNonCodingTabs(previousVisibleTabs, builtinSet, otherTabKeys);

  return [...codingWithSlots, ...visibleOther];
};

/**
 * Rebuild `visibleTabs` after toggling a built-in coding tab in Settings.
 * Existing plugin tab slots (active or temporarily disabled) keep their order;
 * unsorted active plugin tabs are not forced into `visibleTabs` until reordered.
 */
export const rebuildVisibleTabsAfterCodingToggle = (
  codingTabOrder: readonly string[],
  previousVisibleTabs: readonly string[],
  toggledKey: string,
  checked: boolean,
  builtinTabKeys: readonly string[],
  activePluginTabKeys: readonly string[],
  otherTabKeys: readonly string[],
): string[] => {
  if (!checked) {
    return previousVisibleTabs.filter((key) => key !== toggledKey);
  }

  const builtinSet = new Set(builtinTabKeys);
  const activePluginSet = new Set(activePluginTabKeys);
  const prevVisibleSet = new Set(previousVisibleTabs);

  const visibleCoding = codingTabOrder.filter(
    (key) =>
      key === toggledKey
      || (builtinSet.has(key) && prevVisibleSet.has(key))
      || (activePluginSet.has(key) && prevVisibleSet.has(key)),
  );
  const codingWithSlots = preserveInactivePluginSlots(
    visibleCoding,
    previousVisibleTabs,
    activePluginSet,
  );
  const visibleOther = collectNonCodingTabs(previousVisibleTabs, builtinSet, otherTabKeys);

  return [...codingWithSlots, ...visibleOther];
};
