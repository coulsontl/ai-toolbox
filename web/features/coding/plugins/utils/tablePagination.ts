/**
 * Shared client-side table pagination helpers for the plugin workbench.
 *
 * Zero `@/` aliases and zero JSON imports so the plain Node test runner can
 * load this module directly.
 */
export const PLUGIN_TABLE_PAGE_SIZE_OPTIONS = [10, 20, 30, 40, 50, 100] as const;

export type PluginTablePageSize = (typeof PLUGIN_TABLE_PAGE_SIZE_OPTIONS)[number];

export const DEFAULT_PLUGIN_TABLE_PAGE_SIZE: PluginTablePageSize = 50;

const PAGE_SIZE_OPTION_SET: ReadonlySet<number> = new Set(PLUGIN_TABLE_PAGE_SIZE_OPTIONS);

/** Accepts numbers or numeric strings (e.g. `localStorage.getItem` results). */
export function normalizePluginTablePageSize(raw: unknown): PluginTablePageSize {
  let candidate = Number.NaN;
  if (typeof raw === 'number') {
    candidate = raw;
  } else if (typeof raw === 'string' && raw.trim() !== '') {
    candidate = Number(raw);
  }
  if (Number.isInteger(candidate) && PAGE_SIZE_OPTION_SET.has(candidate)) {
    return candidate as PluginTablePageSize;
  }
  return DEFAULT_PLUGIN_TABLE_PAGE_SIZE;
}

export interface PaginatedSlice<T> {
  pageItems: T[];
  page: number;
  pageCount: number;
  startIndex: number;
  endIndex: number;
  total: number;
}

export function paginateItems<T>(
  items: readonly T[],
  page: number,
  pageSize: number,
): PaginatedSlice<T> {
  const total = items.length;
  if (total === 0) {
    return {
      pageItems: [],
      page: 1,
      pageCount: 1,
      startIndex: 0,
      endIndex: 0,
      total: 0,
    };
  }

  const safePageSize = Number.isFinite(pageSize) && pageSize >= 1
    ? Math.trunc(pageSize)
    : DEFAULT_PLUGIN_TABLE_PAGE_SIZE;
  const pageCount = Math.max(1, Math.ceil(total / safePageSize));
  const requestedPage = Number.isFinite(page) ? Math.trunc(page) : 1;
  const safePage = Math.min(Math.max(1, requestedPage), pageCount);
  const offset = (safePage - 1) * safePageSize;
  const pageItems = items.slice(offset, offset + safePageSize);

  return {
    pageItems,
    page: safePage,
    pageCount,
    startIndex: offset + 1,
    endIndex: offset + pageItems.length,
    total,
  };
}
