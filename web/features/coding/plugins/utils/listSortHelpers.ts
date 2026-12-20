/**
 * Pure ordering helpers for the channel table and sidebar plugin pages.
 *
 * Zero React, Tauri or JSON runtime dependencies (type-only imports are
 * erased) so the plain Node test runner can load this module directly.
 */

import type { PluginListSortMode } from '@/services';
import type { ChannelListRow } from './customChannelHelpers';

export const DEFAULT_PLUGIN_LIST_SORT_MODE: PluginListSortMode = 'default';

/**
 * Keep the explicit custom and name-sort modes; `'default'`, blanks and any
 * unknown value fall back to the default (backend/original) order.
 */
export function normalizePluginListSortMode(raw: unknown): PluginListSortMode {
  if (raw === 'custom' || raw === 'name_asc' || raw === 'name_desc') {
    return raw;
  }
  return DEFAULT_PLUGIN_LIST_SORT_MODE;
}

/** Trim ids, drop blanks and dedupe while keeping first-seen order. */
export function normalizePluginOrderIds(ids: readonly string[] | undefined): string[] {
  if (!ids || ids.length === 0) {
    return [];
  }
  const seen = new Set<string>();
  const normalized: string[] = [];
  for (const raw of ids) {
    if (typeof raw !== 'string') {
      continue;
    }
    const id = raw.trim();
    if (!id || seen.has(id)) {
      continue;
    }
    seen.add(id);
    normalized.push(id);
  }
  return normalized;
}

/**
 * Put items listed in `customOrder` first (ordered by their index there),
 * then keep every unlisted item in its original relative order.
 */
export function sortItemsByCustomOrder<T>(
  items: readonly T[],
  getId: (item: T) => string,
  customOrder: readonly string[],
): T[] {
  if (items.length === 0) {
    return [];
  }
  const normalizedOrder = normalizePluginOrderIds(customOrder);
  if (normalizedOrder.length === 0) {
    return [...items];
  }
  const orderIndexById = new Map<string, number>();
  normalizedOrder.forEach((id, index) => {
    orderIndexById.set(id, index);
  });

  const orderedItems: T[] = [];
  const unlistedItems: T[] = [];
  for (const item of items) {
    const id = getId(item).trim();
    if (orderIndexById.has(id)) {
      orderedItems.push(item);
    } else {
      unlistedItems.push(item);
    }
  }
  orderedItems.sort(
    (left, right) =>
      (orderIndexById.get(getId(left).trim()) ?? 0)
      - (orderIndexById.get(getId(right).trim()) ?? 0),
  );
  return [...orderedItems, ...unlistedItems];
}

function compareText(
  left: string,
  right: string,
  locale?: string,
): number {
  return left.localeCompare(right, locale, { sensitivity: 'base', numeric: true });
}

/**
 * Sort channel rows by the active mode.
 *
 * Default mode keeps the backend/original row order and ignores `customOrder`;
 * custom mode follows the persisted channel-id order; name modes compare the
 * display name (falling back to the id) and break ties on the channel id so
 * equal names stay deterministic.
 */
export function sortChannelRows(
  rows: readonly ChannelListRow[],
  sortMode: PluginListSortMode,
  customOrder: readonly string[],
  locale?: string,
): ChannelListRow[] {
  const mode = normalizePluginListSortMode(sortMode);
  if (mode === 'default') {
    return [...rows];
  }
  if (mode === 'custom') {
    return sortItemsByCustomOrder(rows, (row) => row.provider.id, customOrder);
  }
  const direction = mode === 'name_desc' ? -1 : 1;
  const sorted = [...rows];
  sorted.sort((left, right) => {
    const leftName = left.provider.name || left.provider.id;
    const rightName = right.provider.name || right.provider.id;
    const nameComparison = compareText(leftName, rightName, locale);
    if (nameComparison !== 0) {
      return nameComparison * direction;
    }
    return compareText(left.provider.id, right.provider.id, locale) * direction;
  });
  return sorted;
}

/**
 * Sort sidebar plugin pages by the active mode.
 *
 * `customOrder` holds `${pluginId}:${pageId}` keys; default mode keeps the
 * backend/original page order and ignores `customOrder`; name modes compare
 * the localized page title and break ties on that key.
 */
export function sortPluginPages<T>(
  pages: readonly T[],
  sortMode: PluginListSortMode,
  customOrder: readonly string[],
  getKey: (page: T) => string,
  getTitle: (page: T) => string,
  locale?: string,
): T[] {
  const mode = normalizePluginListSortMode(sortMode);
  if (mode === 'default') {
    return [...pages];
  }
  if (mode === 'custom') {
    return sortItemsByCustomOrder(pages, getKey, customOrder);
  }
  const direction = mode === 'name_desc' ? -1 : 1;
  const sorted = [...pages];
  sorted.sort((left, right) => {
    const titleComparison = compareText(getTitle(left), getTitle(right), locale);
    if (titleComparison !== 0) {
      return titleComparison * direction;
    }
    return compareText(getKey(left), getKey(right), locale) * direction;
  });
  return sorted;
}

/**
 * Move `activeId` to `overId`'s slot inside the full custom order.
 *
 * Reordering the complete id list (not just the visible page) keeps rows
 * hidden by filters or on other pages intact in their relative order.
 * Returns `null` when either id is missing or they are the same.
 */
export function reorderIdsByDrag(
  fullOrderedIds: readonly string[],
  activeId: string,
  overId: string,
): string[] | null {
  const fromIndex = fullOrderedIds.indexOf(activeId);
  const toIndex = fullOrderedIds.indexOf(overId);
  if (fromIndex < 0 || toIndex < 0 || fromIndex === toIndex) {
    return null;
  }
  const next = [...fullOrderedIds];
  const [movedId] = next.splice(fromIndex, 1);
  next.splice(toIndex, 0, movedId);
  return next;
}
