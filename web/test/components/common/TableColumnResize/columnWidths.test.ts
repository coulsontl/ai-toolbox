/// <reference types="node" />

import assert from 'node:assert/strict';
import test from 'node:test';

import {
  DEFAULT_MAX_COLUMN_WIDTH,
  applyResizableGridTrack,
  buildColumnWidthSpecs,
  buildResizableGridLayout,
  clampColumnWidth,
  computeResizableTableScrollX,
  normalizeColumnWidths,
  readPersistedColumnWidths,
  writePersistedColumnWidths,
} from '../../../../components/common/TableColumnResize/columnWidths.ts';
import type {
  ColumnWidthSpecs,
  ColumnWidthsMap,
  ResizableGridColumnDef,
} from '../../../../components/common/TableColumnResize/columnWidths.ts';

type ColumnKey = 'name' | 'status' | 'count';

const specs: ColumnWidthSpecs<ColumnKey> = {
  name: { minWidth: 80 },
  status: { minWidth: 60, maxWidth: 200 },
  count: { minWidth: 50, maxWidth: 150 },
};

function createMemoryStorage() {
  const entries = new Map<string, string>();
  const removedKeys: string[] = [];
  const storage = {
    getItem: (key: string): string | null => entries.get(key) ?? null,
    setItem: (key: string, value: string): void => {
      entries.set(key, value);
    },
    removeItem: (key: string): void => {
      removedKeys.push(key);
      entries.delete(key);
    },
  };
  return { entries, removedKeys, storage };
}

test('clampColumnWidth enforces lower and upper bounds', () => {
  assert.equal(DEFAULT_MAX_COLUMN_WIDTH, 1200);
  assert.equal(clampColumnWidth(20, { minWidth: 60 }), 60);
  assert.equal(clampColumnWidth(850, { minWidth: 60 }), 850);
  assert.equal(clampColumnWidth(2000, { minWidth: 60 }), 1200);
  assert.equal(clampColumnWidth(2000, { minWidth: 60, maxWidth: 300 }), 300);
  assert.equal(clampColumnWidth(120, { minWidth: 60, maxWidth: 300 }), 120);
});

test('clampColumnWidth rounds values and uses at least 1px as minimum', () => {
  assert.equal(clampColumnWidth(120.6, { minWidth: 60 }), 121);
  assert.equal(clampColumnWidth(120.4, { minWidth: 60 }), 120);
  assert.equal(clampColumnWidth(10.4, { minWidth: 0 }), 10);
  assert.equal(clampColumnWidth(0, { minWidth: 0 }), 1);
  assert.equal(clampColumnWidth(10, { minWidth: 60.6 }), 61);
});

test('clampColumnWidth falls back to min for non-finite values', () => {
  assert.equal(clampColumnWidth(Number.NaN, { minWidth: 80 }), 80);
  assert.equal(clampColumnWidth(Number.POSITIVE_INFINITY, { minWidth: 80 }), 80);
  assert.equal(clampColumnWidth(Number.NEGATIVE_INFINITY, { minWidth: 80 }), 80);
});

test('clampColumnWidth treats maxWidth below minWidth as minWidth', () => {
  assert.equal(clampColumnWidth(200, { minWidth: 120, maxWidth: 80 }), 120);
  assert.equal(clampColumnWidth(50, { minWidth: 120, maxWidth: 80 }), 120);
});

test('normalizeColumnWidths ignores unknown keys and invalid values', () => {
  assert.deepEqual(
    normalizeColumnWidths({ name: 120, unknown: 300 }, specs),
    { name: 120 },
  );
  assert.deepEqual(
    normalizeColumnWidths(
      {
        name: 0,
        status: -10,
        count: '120',
      },
      specs,
    ),
    {},
  );
  assert.deepEqual(
    normalizeColumnWidths({ name: Number.NaN, status: Number.POSITIVE_INFINITY }, specs),
    {},
  );
  assert.deepEqual(normalizeColumnWidths(null, specs), {});
  assert.deepEqual(normalizeColumnWidths(undefined, specs), {});
  assert.deepEqual(normalizeColumnWidths([], specs), {});
  assert.deepEqual(normalizeColumnWidths([120, 60], specs), {});
  assert.deepEqual(normalizeColumnWidths('120', specs), {});
});

test('normalizeColumnWidths keeps valid values and clamps them', () => {
  assert.deepEqual(
    normalizeColumnWidths(
      {
        name: 20,
        status: 999,
        count: 88.6,
      },
      specs,
    ),
    { name: 80, status: 200, count: 89 },
  );
  assert.deepEqual(
    normalizeColumnWidths({ name: 120, status: 150, count: 100 }, specs),
    { name: 120, status: 150, count: 100 },
  );
});

test('readPersistedColumnWidths and writePersistedColumnWidths round-trip clamped widths', () => {
  const { entries, storage } = createMemoryStorage();

  writePersistedColumnWidths(
    'table-widths',
    { name: 150, status: 9999, count: 10 },
    specs,
    storage,
  );

  assert.deepEqual(JSON.parse(entries.get('table-widths') ?? '{}'), {
    name: 150,
    status: 200,
    count: 50,
  });
  assert.deepEqual(readPersistedColumnWidths('table-widths', specs, storage), {
    name: 150,
    status: 200,
    count: 50,
  });
});

test('readPersistedColumnWidths falls back to an empty map for missing or corrupted data', () => {
  const { entries, storage } = createMemoryStorage();

  assert.deepEqual(readPersistedColumnWidths('missing', specs, storage), {});

  entries.set('broken-json', '{not-valid-json');
  assert.deepEqual(readPersistedColumnWidths('broken-json', specs, storage), {});

  entries.set('json-null', 'null');
  assert.deepEqual(readPersistedColumnWidths('json-null', specs, storage), {});

  entries.set('json-array', '[120, 60]');
  assert.deepEqual(readPersistedColumnWidths('json-array', specs, storage), {});
});

test('writePersistedColumnWidths removes the key when normalized widths are empty', () => {
  const { entries, removedKeys, storage } = createMemoryStorage();

  writePersistedColumnWidths('table-widths', { name: 160 }, specs, storage);
  assert.ok(entries.has('table-widths'));

  writePersistedColumnWidths('table-widths', {}, specs, storage);
  assert.deepEqual(removedKeys, ['table-widths']);
  assert.equal(entries.has('table-widths'), false);

  writePersistedColumnWidths('table-widths', { status: 0 }, specs, storage);
  assert.deepEqual(removedKeys, ['table-widths', 'table-widths']);
});

test('persisted width helpers tolerate unavailable or throwing storage', () => {
  const throwingStorage = {
    getItem: (): string | null => {
      throw new Error('storage unavailable');
    },
    setItem: (): void => {
      throw new Error('quota exceeded');
    },
    removeItem: (): void => {
      throw new Error('storage unavailable');
    },
  };

  assert.deepEqual(readPersistedColumnWidths('table-widths', specs, throwingStorage), {});
  assert.doesNotThrow(() =>
    writePersistedColumnWidths('table-widths', { name: 120 }, specs, throwingStorage),
  );
  assert.doesNotThrow(() =>
    writePersistedColumnWidths('table-widths', {}, specs, throwingStorage),
  );
  assert.deepEqual(readPersistedColumnWidths('table-widths', specs, null), {});
  assert.doesNotThrow(() =>
    writePersistedColumnWidths('table-widths', { name: 120 }, specs, null),
  );
});

test('applyResizableGridTrack keeps the default track without a custom width', () => {
  assert.deepEqual(applyResizableGridTrack('minmax(120px, 1fr)', 120), {
    track: 'minmax(120px, 1fr)',
    minWidth: 120,
  });
  assert.deepEqual(applyResizableGridTrack('minmax(120px, 1fr)', 120, 0), {
    track: 'minmax(120px, 1fr)',
    minWidth: 120,
  });
  assert.deepEqual(applyResizableGridTrack('minmax(120px, 1fr)', 120, -20), {
    track: 'minmax(120px, 1fr)',
    minWidth: 120,
  });
  assert.deepEqual(applyResizableGridTrack('minmax(120px, 1fr)', 120, Number.NaN), {
    track: 'minmax(120px, 1fr)',
    minWidth: 120,
  });
});

test('applyResizableGridTrack clamps custom widths into pixel tracks', () => {
  assert.deepEqual(
    applyResizableGridTrack('minmax(120px, 1fr)', 120, 260, { minWidth: 80, maxWidth: 400 }),
    { track: '260px', minWidth: 260 },
  );
  assert.deepEqual(
    applyResizableGridTrack('minmax(120px, 1fr)', 120, 20, { minWidth: 80, maxWidth: 400 }),
    { track: '80px', minWidth: 80 },
  );
  assert.deepEqual(
    applyResizableGridTrack('minmax(120px, 1fr)', 120, 900, { minWidth: 80, maxWidth: 400 }),
    { track: '400px', minWidth: 400 },
  );
  assert.deepEqual(applyResizableGridTrack('minmax(120px, 1fr)', 120, 50), {
    track: '120px',
    minWidth: 120,
  });
  assert.deepEqual(applyResizableGridTrack('minmax(120px, 1fr)', 120, 1000), {
    track: '1000px',
    minWidth: 1000,
  });
  assert.deepEqual(applyResizableGridTrack('minmax(120px, 1fr)', 120, 1500), {
    track: `${DEFAULT_MAX_COLUMN_WIDTH}px`,
    minWidth: DEFAULT_MAX_COLUMN_WIDTH,
  });
  assert.deepEqual(applyResizableGridTrack('minmax(120px, 1fr)', 120, 200.6), {
    track: '201px',
    minWidth: 201,
  });
});

test('computeResizableTableScrollX sums default and customized column widths', () => {
  const columns: readonly { key: ColumnKey; defaultWidth: number }[] = [
    { key: 'name', defaultWidth: 220 },
    { key: 'status', defaultWidth: 120 },
    { key: 'count', defaultWidth: 100 },
  ];

  assert.equal(computeResizableTableScrollX(columns, {}, specs, 300), 440);
  assert.equal(computeResizableTableScrollX(columns, { name: 300 }, specs, 300), 520);
  assert.equal(computeResizableTableScrollX(columns, { name: 150.6 }, specs, 300), 371);
});

test('computeResizableTableScrollX clamps customized widths and respects minScrollX', () => {
  const columns: readonly { key: ColumnKey; defaultWidth: number }[] = [
    { key: 'name', defaultWidth: 220 },
    { key: 'status', defaultWidth: 120 },
    { key: 'count', defaultWidth: 100 },
  ];

  // `name` has no explicit maxWidth, so it clamps to DEFAULT_MAX_COLUMN_WIDTH.
  assert.equal(
    computeResizableTableScrollX(columns, { name: 9999 }, specs, 300),
    DEFAULT_MAX_COLUMN_WIDTH + 120 + 100,
  );
  // `status` clamps to its explicit maxWidth of 200.
  assert.equal(computeResizableTableScrollX(columns, { status: 9999 }, specs, 300), 520);
  assert.equal(
    computeResizableTableScrollX(columns, { name: 10, status: 10, count: 10 }, specs, 300),
    300,
  );
  assert.equal(
    computeResizableTableScrollX(
      columns,
      { name: 0, status: Number.NaN } as ColumnWidthsMap<ColumnKey>,
      specs,
      300,
    ),
    440,
  );
  assert.equal(computeResizableTableScrollX(columns, {}, specs, 900), 900);
  assert.equal(computeResizableTableScrollX(columns, {}, specs, 500.4), 500);
  assert.equal(computeResizableTableScrollX(columns, {}, specs, 500.6), 501);
});

test('buildColumnWidthSpecs maps every column definition to a width spec', () => {
  const columns: readonly ResizableGridColumnDef<ColumnKey>[] = [
    { key: 'name', track: 'minmax(120px, 1fr)', minWidth: 80, defaultMinWidth: 260 },
    { key: 'status', track: 'minmax(90px, 1fr)', minWidth: 60, maxWidth: 200 },
    { key: 'count', track: '80px', minWidth: 50, resizable: false },
  ];

  // Width specs use `minWidth` (drag shrink lower bound), not `defaultMinWidth`.
  assert.deepEqual(buildColumnWidthSpecs(columns), {
    name: { minWidth: 80 },
    status: { minWidth: 60, maxWidth: 200 },
    count: { minWidth: 50 },
  });
});

test('buildColumnWidthSpecs uses minWidth as the persisted shrink lower bound', () => {
  type GridKey = 'name';
  const columns: readonly ResizableGridColumnDef<GridKey>[] = [
    { key: 'name', track: 'minmax(320px, 1.4fr)', minWidth: 120, defaultMinWidth: 320 },
  ];
  const columnSpecs = buildColumnWidthSpecs(columns);

  assert.deepEqual(normalizeColumnWidths({ name: 200 }, columnSpecs), { name: 200 });
  assert.deepEqual(normalizeColumnWidths({ name: 50 }, columnSpecs), { name: 120 });
});

test('buildResizableGridLayout keeps default tracks without custom widths', () => {
  type GridKey = 'select' | 'name' | 'status' | 'actions';
  const columns: readonly ResizableGridColumnDef<GridKey>[] = [
    { key: 'select', track: '32px', minWidth: 32, resizable: false },
    { key: 'name', track: 'minmax(140px, 1.4fr)', minWidth: 120 },
    { key: 'status', track: 'minmax(100px, 1fr)', minWidth: 80, maxWidth: 220 },
    { key: 'actions', track: '72px', minWidth: 72, resizable: false },
  ];

  assert.deepEqual(buildResizableGridLayout({ columns }), {
    gridTemplateColumns: '32px minmax(140px, 1.4fr) minmax(100px, 1fr) 72px',
    minWidth: 32 + 120 + 80 + 72,
  });
});

test('buildResizableGridLayout overrides resizable tracks and clamps custom widths', () => {
  type GridKey = 'select' | 'name' | 'status' | 'actions';
  const columns: readonly ResizableGridColumnDef<GridKey>[] = [
    { key: 'select', track: '32px', minWidth: 32, resizable: false },
    { key: 'name', track: 'minmax(140px, 1.4fr)', minWidth: 120 },
    { key: 'status', track: 'minmax(100px, 1fr)', minWidth: 80, maxWidth: 220 },
    { key: 'actions', track: '72px', minWidth: 72, resizable: false },
  ];

  const layout = buildResizableGridLayout({
    columns,
    widths: { name: 260, status: 999 },
  });

  assert.equal(layout.gridTemplateColumns, '32px 260px 220px 72px');
  assert.equal(layout.minWidth, 32 + 260 + 220 + 72);

  const clampedLayout = buildResizableGridLayout({
    columns,
    widths: { name: 20, status: 20 },
  });

  assert.equal(clampedLayout.gridTemplateColumns, '32px 120px 80px 72px');
  assert.equal(clampedLayout.minWidth, 32 + 120 + 80 + 72);
});

test('buildResizableGridLayout ignores custom widths for non-resizable columns', () => {
  type GridKey = 'select' | 'name' | 'status' | 'actions';
  const columns: readonly ResizableGridColumnDef<GridKey>[] = [
    { key: 'select', track: '32px', minWidth: 32, resizable: false },
    { key: 'name', track: 'minmax(140px, 1.4fr)', minWidth: 120 },
    { key: 'status', track: 'minmax(100px, 1fr)', minWidth: 80, maxWidth: 220 },
    { key: 'actions', track: '72px', minWidth: 72, resizable: false },
  ];

  const layout = buildResizableGridLayout({
    columns,
    widths: { select: 200, name: 180, actions: 150 },
  });

  assert.equal(layout.gridTemplateColumns, '32px 180px minmax(100px, 1fr) 72px');
  assert.equal(layout.minWidth, 32 + 180 + 80 + 72);
});

test('buildResizableGridLayout accounts for gap and horizontalPadding', () => {
  type GridKey = 'select' | 'name' | 'status' | 'actions';
  const columns: readonly ResizableGridColumnDef<GridKey>[] = [
    { key: 'select', track: '32px', minWidth: 32, resizable: false },
    { key: 'name', track: 'minmax(140px, 1.4fr)', minWidth: 120 },
    { key: 'status', track: 'minmax(100px, 1fr)', minWidth: 80, maxWidth: 220 },
    { key: 'actions', track: '72px', minWidth: 72, resizable: false },
  ];

  assert.equal(
    buildResizableGridLayout({ columns, gap: 10, horizontalPadding: 32 }).minWidth,
    32 + 120 + 80 + 72 + 32 + 10 * 3,
  );
  assert.equal(
    buildResizableGridLayout({ columns, gap: 8, horizontalPadding: 24 }).minWidth,
    32 + 120 + 80 + 72 + 24 + 8 * 3,
  );
  assert.equal(
    buildResizableGridLayout({
      columns: [{ key: 'name', track: 'minmax(140px, 1fr)', minWidth: 120 }],
      gap: 10,
      horizontalPadding: 16,
    }).minWidth,
    120 + 16,
  );
});

test('buildResizableGridLayout separates defaultMinWidth from the shrink lower bound', () => {
  type GridKey = 'name' | 'status';
  const columns: readonly ResizableGridColumnDef<GridKey>[] = [
    { key: 'name', track: 'minmax(320px, 1.4fr)', minWidth: 120, defaultMinWidth: 320 },
    {
      key: 'status',
      track: 'minmax(100px, 1fr)',
      minWidth: 80,
      defaultMinWidth: 140,
      maxWidth: 300,
    },
  ];

  const defaultLayout = buildResizableGridLayout({ columns });
  assert.equal(defaultLayout.gridTemplateColumns, 'minmax(320px, 1.4fr) minmax(100px, 1fr)');
  assert.equal(defaultLayout.minWidth, 320 + 140);

  // Custom widths may shrink below defaultMinWidth down to minWidth, and the
  // table minWidth shrinks with them.
  const shrunkLayout = buildResizableGridLayout({ columns, widths: { name: 200, status: 90 } });
  assert.equal(shrunkLayout.gridTemplateColumns, '200px 90px');
  assert.equal(shrunkLayout.minWidth, 200 + 90);

  const lowerBoundLayout = buildResizableGridLayout({ columns, widths: { name: 50, status: 20 } });
  assert.equal(lowerBoundLayout.gridTemplateColumns, '120px 80px');
  assert.equal(lowerBoundLayout.minWidth, 120 + 80);

  const upperBoundLayout = buildResizableGridLayout({ columns, widths: { status: 900 } });
  assert.equal(upperBoundLayout.gridTemplateColumns, 'minmax(320px, 1.4fr) 300px');
  assert.equal(upperBoundLayout.minWidth, 320 + 300);
});

test('buildResizableGridLayout applies defaultMinWidth to non-resizable columns', () => {
  type GridKey = 'select' | 'name';
  const columns: readonly ResizableGridColumnDef<GridKey>[] = [
    { key: 'select', track: '40px', minWidth: 24, defaultMinWidth: 40, resizable: false },
    { key: 'name', track: 'minmax(200px, 1fr)', minWidth: 100, defaultMinWidth: 200 },
  ];

  const layout = buildResizableGridLayout({ columns, widths: { select: 200, name: 150 } });
  assert.equal(layout.gridTemplateColumns, '40px 150px');
  assert.equal(layout.minWidth, 40 + 150);
});
