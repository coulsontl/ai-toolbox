export const PLUGIN_AGENT_TAB_PREFIX = 'agent:';

export const isPluginAgentTabKey = (key: string): boolean =>
  key.startsWith(PLUGIN_AGENT_TAB_PREFIX);

/**
 * Resolve the ordered coding sub-tabs shown in the top header.
 *
 * - Built-in tabs are gated and ordered by `visibleTabs`.
 * - Plugin agent tabs (`agent:*`) are gated by `agentTabs` (managed in Plugins),
 *   positioned by `visibleTabs` when present, and appended at the end otherwise.
 */
export const resolveOrderedCodingSubTabs = <T extends { key: string }>(
  builtinSubTabs: readonly T[],
  agentTabs: readonly T[],
  visibleTabs: readonly string[],
): T[] => {
  const builtinMap = new Map<string, T>();
  for (const tab of builtinSubTabs) {
    builtinMap.set(tab.key, tab);
  }
  const agentMap = new Map<string, T>();
  for (const tab of agentTabs) {
    agentMap.set(tab.key, tab);
  }

  const ordered: T[] = [];
  const seen = new Set<string>();

  for (const key of visibleTabs) {
    if (seen.has(key)) {
      continue;
    }
    const tab = builtinMap.get(key) ?? agentMap.get(key);
    if (!tab) {
      continue;
    }
    seen.add(key);
    ordered.push(tab);
  }

  for (const tab of agentTabs) {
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
 * active plugin agent tab. Keeps `previousOrder` intact whenever it already
 * matches the visible sequence and active tab set so toggling a tab or moving
 * a hidden chip does not jump unrelated chips around.
 */
export const buildCodingTabOrder = (
  builtinTabKeys: readonly string[],
  activeAgentTabKeys: readonly string[],
  visibleTabs: readonly string[],
  previousOrder?: readonly string[],
): string[] => {
  const builtinSet = new Set(builtinTabKeys);
  const activeAgentSet = new Set(activeAgentTabKeys);

  const visibleSequence: string[] = [];
  const visibleSequenceSet = new Set<string>();

  for (const key of visibleTabs) {
    if (visibleSequenceSet.has(key)) {
      continue;
    }
    if (builtinSet.has(key) || activeAgentSet.has(key)) {
      visibleSequenceSet.add(key);
      visibleSequence.push(key);
    }
  }

  for (const key of activeAgentTabKeys) {
    if (visibleSequenceSet.has(key)) {
      continue;
    }
    visibleSequenceSet.add(key);
    visibleSequence.push(key);
  }

  if (previousOrder) {
    const expectedSize = builtinSet.size + activeAgentSet.size;
    const prevUnique = new Set(previousOrder);
    const hasExactMembers =
      previousOrder.length === expectedSize
      && prevUnique.size === expectedSize
      && previousOrder.every((key) => builtinSet.has(key) || activeAgentSet.has(key));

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

const preserveInactiveAgentSlots = (
  nextVisibleCoding: readonly string[],
  previousVisibleTabs: readonly string[],
  activeAgentSet: ReadonlySet<string>,
): string[] => {
  const result = [...nextVisibleCoding];
  const resultSet = new Set(result);

  for (let i = 0; i < previousVisibleTabs.length; i++) {
    const key = previousVisibleTabs[i];
    if (!isPluginAgentTabKey(key) || activeAgentSet.has(key) || resultSet.has(key)) {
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
    if (builtinSet.has(key) || isPluginAgentTabKey(key) || otherSeen.has(key)) {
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
 * plugin agent tab while keeping any temporarily disabled plugin tab slots.
 */
export const rebuildVisibleTabsAfterCodingReorder = (
  newCodingOrder: readonly string[],
  previousVisibleTabs: readonly string[],
  builtinTabKeys: readonly string[],
  activeAgentTabKeys: readonly string[],
  otherTabKeys: readonly string[],
): string[] => {
  const builtinSet = new Set(builtinTabKeys);
  const activeAgentSet = new Set(activeAgentTabKeys);
  const prevVisibleSet = new Set(previousVisibleTabs);

  const visibleCoding = newCodingOrder.filter(
    (key) => activeAgentSet.has(key) || (builtinSet.has(key) && prevVisibleSet.has(key)),
  );
  const codingWithSlots = preserveInactiveAgentSlots(
    visibleCoding,
    previousVisibleTabs,
    activeAgentSet,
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
  activeAgentTabKeys: readonly string[],
  otherTabKeys: readonly string[],
): string[] => {
  if (!checked) {
    return previousVisibleTabs.filter((key) => key !== toggledKey);
  }

  const builtinSet = new Set(builtinTabKeys);
  const activeAgentSet = new Set(activeAgentTabKeys);
  const prevVisibleSet = new Set(previousVisibleTabs);

  const visibleCoding = codingTabOrder.filter(
    (key) =>
      key === toggledKey
      || (builtinSet.has(key) && prevVisibleSet.has(key))
      || (activeAgentSet.has(key) && prevVisibleSet.has(key)),
  );
  const codingWithSlots = preserveInactiveAgentSlots(
    visibleCoding,
    previousVisibleTabs,
    activeAgentSet,
  );
  const visibleOther = collectNonCodingTabs(previousVisibleTabs, builtinSet, otherTabKeys);

  return [...codingWithSlots, ...visibleOther];
};
