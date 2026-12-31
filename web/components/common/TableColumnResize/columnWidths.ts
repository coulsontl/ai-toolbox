/**
 * Pure column-width helpers shared by CSS Grid tables and Ant Design tables.
 *
 * This module intentionally has zero React / DOM / `@/` runtime dependencies
 * so Node-based `pnpm run test:web` can import it directly.
 */

export const DEFAULT_MAX_COLUMN_WIDTH = 1200;

export interface ColumnWidthSpec {
  minWidth: number;
  maxWidth?: number;
}

export type ColumnWidthSpecs<K extends string = string> = Readonly<
  Record<K, ColumnWidthSpec>
>;

export type ColumnWidthsMap<K extends string = string> = Partial<Record<K, number>>;

export interface ResizableGridColumnDef<K extends string = string> {
  key: K;
  track: string;
  /** Drag shrink lower bound; also the minimum used by width specs and clamping. */
  minWidth: number;
  /** Default minimum width contributed to table minWidth before customization. Defaults to `minWidth`. */
  defaultMinWidth?: number;
  maxWidth?: number;
  /** Defaults to true. Set false for fixed utility columns (checkbox / drag handle). */
  resizable?: boolean;
}

export function clampColumnWidth(width: number, spec: ColumnWidthSpec): number {
  const min = Math.max(1, Math.round(spec.minWidth));
  const max = Math.max(min, Math.round(spec.maxWidth ?? DEFAULT_MAX_COLUMN_WIDTH));
  if (!Number.isFinite(width)) {
    return min;
  }
  return Math.min(max, Math.max(min, Math.round(width)));
}

export function normalizeColumnWidths<K extends string>(
  raw: unknown,
  specs: ColumnWidthSpecs<K>,
): ColumnWidthsMap<K> {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return {};
  }

  const source = raw as Record<string, unknown>;
  const normalized: ColumnWidthsMap<K> = {};
  for (const key of Object.keys(specs) as K[]) {
    const value = source[key];
    if (typeof value === 'number' && Number.isFinite(value) && value > 0) {
      normalized[key] = clampColumnWidth(value, specs[key]);
    }
  }
  return normalized;
}

export function readPersistedColumnWidths<K extends string>(
  storageKey: string,
  specs: ColumnWidthSpecs<K>,
  storage: Pick<Storage, 'getItem'> | null = typeof window !== 'undefined'
    ? window.localStorage
    : null,
): ColumnWidthsMap<K> {
  if (!storage) {
    return {};
  }

  try {
    const rawValue = storage.getItem(storageKey);
    if (!rawValue) {
      return {};
    }
    return normalizeColumnWidths(JSON.parse(rawValue), specs);
  } catch {
    return {};
  }
}

export function writePersistedColumnWidths<K extends string>(
  storageKey: string,
  widths: ColumnWidthsMap<K>,
  specs: ColumnWidthSpecs<K>,
  storage: Pick<Storage, 'setItem' | 'removeItem'> | null = typeof window !== 'undefined'
    ? window.localStorage
    : null,
): void {
  if (!storage) {
    return;
  }

  const normalized = normalizeColumnWidths(widths, specs);
  try {
    if (Object.keys(normalized).length === 0) {
      storage.removeItem(storageKey);
    } else {
      storage.setItem(storageKey, JSON.stringify(normalized));
    }
  } catch {
    // Storage can fail (quota, private mode, disabled localStorage); widths
    // simply stay in memory for the current session.
  }
}

export function applyResizableGridTrack(
  defaultTrack: string,
  defaultMinWidth: number,
  customWidth?: number,
  spec?: ColumnWidthSpec,
): { track: string; minWidth: number } {
  if (typeof customWidth === 'number' && Number.isFinite(customWidth) && customWidth > 0) {
    const clamped = clampColumnWidth(customWidth, spec ?? { minWidth: defaultMinWidth });
    return { track: `${clamped}px`, minWidth: clamped };
  }
  return { track: defaultTrack, minWidth: defaultMinWidth };
}

export function computeResizableTableScrollX<K extends string>(
  columns: readonly { key: K; defaultWidth: number }[],
  widths: ColumnWidthsMap<K>,
  specs: ColumnWidthSpecs<K>,
  minScrollX: number,
): number {
  let totalWidth = 0;
  for (const column of columns) {
    const customWidth = widths[column.key];
    if (typeof customWidth === 'number' && Number.isFinite(customWidth) && customWidth > 0) {
      totalWidth += clampColumnWidth(customWidth, specs[column.key]);
    } else {
      totalWidth += column.defaultWidth;
    }
  }
  return Math.round(Math.max(totalWidth, minScrollX));
}

export function buildColumnWidthSpecs<K extends string>(
  columns: readonly ResizableGridColumnDef<K>[],
): ColumnWidthSpecs<K> {
  const specs: Partial<Record<K, ColumnWidthSpec>> = {};
  for (const column of columns) {
    specs[column.key] = column.maxWidth !== undefined
      ? { minWidth: column.minWidth, maxWidth: column.maxWidth }
      : { minWidth: column.minWidth };
  }
  return specs as ColumnWidthSpecs<K>;
}

export function buildResizableGridLayout<K extends string>(options: {
  columns: readonly ResizableGridColumnDef<K>[];
  widths?: ColumnWidthsMap<K>;
  gap?: number;
  horizontalPadding?: number;
}): { gridTemplateColumns: string; minWidth: number } {
  const tracks: string[] = [];
  const minWidths: number[] = [];
  for (const column of options.columns) {
    const defaultMin = column.defaultMinWidth ?? column.minWidth;
    const resolved = column.resizable !== false
      ? applyResizableGridTrack(column.track, defaultMin, options.widths?.[column.key], {
          minWidth: column.minWidth,
          maxWidth: column.maxWidth,
        })
      : { track: column.track, minWidth: defaultMin };
    tracks.push(resolved.track);
    minWidths.push(resolved.minWidth);
  }
  const minWidth = minWidths.reduce((sum, width) => sum + width, 0)
    + (options.horizontalPadding ?? 0)
    + (options.gap ?? 0) * Math.max(0, tracks.length - 1);
  return {
    gridTemplateColumns: tracks.join(' '),
    minWidth,
  };
}
