import { useCallback, useEffect, useRef, useState } from 'react';
import type React from 'react';

import {
  clampColumnWidth,
  readPersistedColumnWidths,
  writePersistedColumnWidths,
} from './columnWidths';
import type { ColumnWidthSpecs, ColumnWidthsMap } from './columnWidths';
import {
  UI_STORAGE_CHANGED_EVENT,
  type UiStorageChangedDetail,
} from '../ControlApiUiStorageBridge/executeUiStorageRequest';

export interface UseResizableColumnsOptions<K extends string> {
  storageKey: string;
  specs: ColumnWidthSpecs<K>;
}

export interface UseResizableColumnsResult<K extends string> {
  columnWidths: ColumnWidthsMap<K>;
  resizingKey: K | null;
  startResize: (
    columnKey: K,
    event: React.PointerEvent<HTMLElement>,
    fallbackWidth?: number,
  ) => void;
  resetColumnWidth: (columnKey: K) => void;
  resetAllColumnWidths: () => void;
}

/**
 * Persisted column-width state for resizable tables.
 *
 * Widths are read synchronously on first render so a persisted layout is
 * restored without a flash. A drag only updates state and writes storage once
 * the pointer actually moves at least 1px (`hasMoved`); a plain click or the
 * double-click reset gesture on the handle must never lock a flexible column
 * to a fixed pixel width.
 */
export function useResizableColumns<K extends string>({
  storageKey,
  specs,
}: UseResizableColumnsOptions<K>): UseResizableColumnsResult<K> {
  const [columnWidths, setColumnWidths] = useState<ColumnWidthsMap<K>>(() =>
    readPersistedColumnWidths(storageKey, specs),
  );
  const [resizingKey, setResizingKey] = useState<K | null>(null);

  const columnWidthsRef = useRef<ColumnWidthsMap<K>>(columnWidths);
  const specsRef = useRef(specs);
  specsRef.current = specs;
  const storageKeyRef = useRef(storageKey);
  storageKeyRef.current = storageKey;
  const cleanupDragRef = useRef<(() => void) | null>(null);
  const lastStorageKeyRef = useRef(storageKey);

  useEffect(() => {
    if (lastStorageKeyRef.current === storageKey) {
      return;
    }
    lastStorageKeyRef.current = storageKey;
    const nextWidths = readPersistedColumnWidths(storageKey, specsRef.current);
    columnWidthsRef.current = nextWidths;
    setColumnWidths(nextWidths);
  }, [storageKey]);

  useEffect(() => {
    const handleUiStorageChanged = (event: Event) => {
      const detail = (event as CustomEvent<UiStorageChangedDetail | undefined>).detail;
      const affectsAllKeys = detail?.all === true;
      const affectsThisTable = Array.isArray(detail?.keys)
        && detail.keys.includes(storageKeyRef.current);
      if (!affectsAllKeys && !affectsThisTable) {
        return;
      }
      const nextWidths = readPersistedColumnWidths(storageKeyRef.current, specsRef.current);
      columnWidthsRef.current = nextWidths;
      setColumnWidths(nextWidths);
    };
    window.addEventListener(UI_STORAGE_CHANGED_EVENT, handleUiStorageChanged);
    return () => {
      window.removeEventListener(UI_STORAGE_CHANGED_EVENT, handleUiStorageChanged);
    };
  }, []);

  useEffect(
    () => () => {
      cleanupDragRef.current?.();
    },
    [],
  );

  const startResize = useCallback(
    (columnKey: K, event: React.PointerEvent<HTMLElement>, fallbackWidth?: number) => {
      if (event.button !== 0) {
        return;
      }
      event.preventDefault();
      event.stopPropagation();

      cleanupDragRef.current?.();

      const handleElement = event.currentTarget;
      const closestRectWidth = handleElement
        .closest('[data-resizable-col], th')
        ?.getBoundingClientRect().width;
      const parentRectWidth = handleElement.parentElement?.getBoundingClientRect().width;
      const measuredWidth = typeof closestRectWidth === 'number' && closestRectWidth > 0
        ? closestRectWidth
        : typeof parentRectWidth === 'number' && parentRectWidth > 0
          ? parentRectWidth
          : 0;
      const startWidth = measuredWidth > 0
        ? measuredWidth
        : columnWidthsRef.current[columnKey]
          ?? fallbackWidth
          ?? specsRef.current[columnKey].minWidth;

      const startClientX = event.clientX;
      const bodyStyle = document.body.style;
      const previousCursor = bodyStyle.cursor;
      const previousUserSelect = bodyStyle.userSelect;
      bodyStyle.cursor = 'col-resize';
      bodyStyle.userSelect = 'none';
      setResizingKey(columnKey);

      let hasMoved = false;
      let isActive = true;

      const handlePointerMove = (moveEvent: PointerEvent) => {
        const deltaX = moveEvent.clientX - startClientX;
        if (!hasMoved && Math.abs(deltaX) < 1) {
          return;
        }
        hasMoved = true;
        const nextWidth = clampColumnWidth(
          startWidth + deltaX,
          specsRef.current[columnKey],
        );
        if (columnWidthsRef.current[columnKey] === nextWidth) {
          return;
        }
        const nextWidths: ColumnWidthsMap<K> = { ...columnWidthsRef.current };
        nextWidths[columnKey] = nextWidth;
        columnWidthsRef.current = nextWidths;
        setColumnWidths(nextWidths);
      };

      const teardownDrag = () => {
        if (!isActive) {
          return;
        }
        isActive = false;
        window.removeEventListener('pointermove', handlePointerMove);
        window.removeEventListener('pointerup', handlePointerUp);
        window.removeEventListener('pointercancel', handlePointerUp);
        bodyStyle.cursor = previousCursor;
        bodyStyle.userSelect = previousUserSelect;
        if (cleanupDragRef.current === teardownDrag) {
          cleanupDragRef.current = null;
        }
      };

      const finishDrag = () => {
        const didMove = hasMoved;
        teardownDrag();
        setResizingKey((current) => (current === columnKey ? null : current));
        if (didMove) {
          writePersistedColumnWidths(
            storageKeyRef.current,
            columnWidthsRef.current,
            specsRef.current,
          );
        }
      };

      const handlePointerUp = () => {
        finishDrag();
      };

      window.addEventListener('pointermove', handlePointerMove);
      window.addEventListener('pointerup', handlePointerUp);
      window.addEventListener('pointercancel', handlePointerUp);
      cleanupDragRef.current = teardownDrag;
    },
    [],
  );

  const resetColumnWidth = useCallback((columnKey: K) => {
    const currentWidths = columnWidthsRef.current;
    if (!Object.prototype.hasOwnProperty.call(currentWidths, columnKey)) {
      return;
    }
    const nextWidths: ColumnWidthsMap<K> = { ...currentWidths };
    delete nextWidths[columnKey];
    columnWidthsRef.current = nextWidths;
    setColumnWidths(nextWidths);
    writePersistedColumnWidths(storageKeyRef.current, nextWidths, specsRef.current);
  }, []);

  const resetAllColumnWidths = useCallback(() => {
    const nextWidths: ColumnWidthsMap<K> = {};
    columnWidthsRef.current = nextWidths;
    setColumnWidths(nextWidths);
    writePersistedColumnWidths(storageKeyRef.current, nextWidths, specsRef.current);
  }, []);

  return {
    columnWidths,
    resizingKey,
    startResize,
    resetColumnWidth,
    resetAllColumnWidths,
  };
}
