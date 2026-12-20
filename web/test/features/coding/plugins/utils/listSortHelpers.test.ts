/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type { PluginProviderRow } from '../../../../../services/pluginsApi.ts';
import type { ChannelListRow } from '../../../../../features/coding/plugins/utils/customChannelHelpers.ts';
import {
  normalizePluginListSortMode,
  normalizePluginOrderIds,
  reorderIdsByDrag,
  sortChannelRows,
  sortItemsByCustomOrder,
  sortPluginPages,
} from '../../../../../features/coding/plugins/utils/listSortHelpers.ts';

const channelRow = (id: string, name: string): ChannelListRow => ({
  provider: { id, name } as PluginProviderRow,
  customChannel: null,
  accountCount: 1,
});

interface PageFixture {
  pluginId: string;
  pageId: string;
  title: string;
}

const pageKey = (page: PageFixture) => `${page.pluginId}:${page.pageId}`;
const pageTitle = (page: PageFixture) => page.title;

test('normalizePluginListSortMode keeps name modes and falls back to custom', () => {
  assert.equal(normalizePluginListSortMode('name_asc'), 'name_asc');
  assert.equal(normalizePluginListSortMode('name_desc'), 'name_desc');
  assert.equal(normalizePluginListSortMode('custom'), 'custom');
  assert.equal(normalizePluginListSortMode('NAME_ASC'), 'custom');
  assert.equal(normalizePluginListSortMode(undefined), 'custom');
  assert.equal(normalizePluginListSortMode(null), 'custom');
  assert.equal(normalizePluginListSortMode(42), 'custom');
});

test('normalizePluginOrderIds trims, drops blanks and dedupes in order', () => {
  assert.deepEqual(normalizePluginOrderIds(undefined), []);
  assert.deepEqual(normalizePluginOrderIds([]), []);
  assert.deepEqual(
    normalizePluginOrderIds([' a ', '', '  ', 'b', 'a', ' c ', 'b']),
    ['a', 'b', 'c'],
  );
});

test('sortItemsByCustomOrder puts listed ids first and keeps unlisted order', () => {
  const items = [
    { id: 'new-a' },
    { id: 'third' },
    { id: 'first' },
    { id: 'new-b' },
    { id: 'second' },
  ];
  const original = [...items];

  const custom = sortItemsByCustomOrder(items, (item) => item.id, [
    ' second ',
    'missing',
    'first',
    'second',
  ]);

  assert.deepEqual(custom.map((item) => item.id), [
    'second',
    'first',
    'new-a',
    'third',
    'new-b',
  ]);
  assert.deepEqual(items, original);
  assert.deepEqual(
    sortItemsByCustomOrder(items, (item) => item.id, []).map((item) => item.id),
    ['new-a', 'third', 'first', 'new-b', 'second'],
  );
});

test('sortChannelRows follows persisted order, then appends unseen channels', () => {
  const rows = [
    channelRow('plugin-a', 'Alpha'),
    channelRow('custom-b', 'Beta'),
    channelRow('plugin-c', 'Gamma'),
    channelRow('custom-d', 'Delta'),
  ];

  assert.deepEqual(
    sortChannelRows(rows, 'custom', ['custom-d', 'plugin-a']).map((row) => row.provider.id),
    ['custom-d', 'plugin-a', 'custom-b', 'plugin-c'],
  );
  assert.deepEqual(
    sortChannelRows(rows, 'custom', []).map((row) => row.provider.id),
    ['plugin-a', 'custom-b', 'plugin-c', 'custom-d'],
  );
  assert.deepEqual(
    sortChannelRows(rows, 'custom', ['missing', 'plugin-c']).map((row) => row.provider.id),
    ['plugin-c', 'plugin-a', 'custom-b', 'custom-d'],
  );
});

test('sortChannelRows sorts by display name case-insensitively with numeric order', () => {
  const rows = [
    channelRow('id-beta', 'Beta'),
    channelRow('id-alpha-10', 'alpha 10'),
    channelRow('id-alpha-2', 'Alpha 2'),
    channelRow('id-charlie', 'charlie'),
    channelRow('id-fallback', ''),
  ];

  assert.deepEqual(
    sortChannelRows(rows, 'name_asc', [], 'en').map((row) => row.provider.id),
    ['id-alpha-2', 'id-alpha-10', 'id-beta', 'id-charlie', 'id-fallback'],
  );
  assert.deepEqual(
    sortChannelRows(rows, 'name_desc', [], 'en').map((row) => row.provider.id),
    ['id-fallback', 'id-charlie', 'id-beta', 'id-alpha-10', 'id-alpha-2'],
  );
});

test('sortChannelRows breaks name ties on channel id deterministically', () => {
  const rows = [
    channelRow('z-id', 'Same'),
    channelRow('a-id', 'same'),
    channelRow('m-id', 'Other'),
  ];

  const ascending = sortChannelRows(rows, 'name_asc', [], 'en');
  assert.deepEqual(ascending.map((row) => row.provider.id), ['m-id', 'a-id', 'z-id']);
  // Descending mirrors the ascending comparator, including the id tie-break.
  assert.deepEqual(
    sortChannelRows(rows, 'name_desc', [], 'en').map((row) => row.provider.id),
    ['z-id', 'a-id', 'm-id'],
  );
});

test('sortPluginPages supports custom, ascending and descending modes', () => {
  const pages: PageFixture[] = [
    { pluginId: 'builtin:search-x', pageId: 'config', title: 'SearchX 配置' },
    { pluginId: 'alpha', pageId: 'main', title: 'Alpha Panel' },
    { pluginId: 'beta', pageId: 'main', title: 'alpha panel' },
    { pluginId: 'alpha', pageId: 'extra', title: 'Zeta Tools' },
  ];

  assert.deepEqual(
    sortPluginPages(
      pages,
      'custom',
      ['beta:main', 'builtin:search-x:config'],
      pageKey,
      pageTitle,
      'en',
    ).map(pageKey),
    [
      'beta:main',
      'builtin:search-x:config',
      'alpha:main',
      'alpha:extra',
    ],
  );

  const ascending = sortPluginPages(pages, 'name_asc', [], pageKey, pageTitle, 'en');
  assert.deepEqual(
    ascending.map(pageKey),
    ['alpha:main', 'beta:main', 'builtin:search-x:config', 'alpha:extra'],
  );
  const descending = sortPluginPages(pages, 'name_desc', [], pageKey, pageTitle, 'en');
  assert.deepEqual(
    descending.map(pageKey),
    [...ascending].reverse().map(pageKey),
  );
});

test('sortPluginPages tie-breaks equal titles by page key', () => {
  const pages: PageFixture[] = [
    { pluginId: 'z-plugin', pageId: 'page', title: 'Tools' },
    { pluginId: 'a-plugin', pageId: 'page', title: 'tools' },
  ];

  assert.deepEqual(
    sortPluginPages(pages, 'name_asc', [], pageKey, pageTitle, 'en').map(pageKey),
    ['a-plugin:page', 'z-plugin:page'],
  );
  assert.deepEqual(
    sortPluginPages(pages, 'name_desc', [], pageKey, pageTitle, 'en').map(pageKey),
    ['z-plugin:page', 'a-plugin:page'],
  );
});

test('reorderIdsByDrag moves the active id and preserves hidden entries', () => {
  const fullOrder = ['p1', 'c1', 'p2', 'c2', 'p3', 'c3'];

  // Filtered view shows p1, p2, p3; dragging p3 onto p1 rearranges only the
  // full order while hidden custom channels keep their relative sequence.
  assert.deepEqual(
    reorderIdsByDrag(fullOrder, 'p3', 'p1'),
    ['p3', 'p1', 'c1', 'p2', 'c2', 'c3'],
  );
  assert.deepEqual(
    reorderIdsByDrag(fullOrder, 'p1', 'p2'),
    ['c1', 'p2', 'p1', 'c2', 'p3', 'c3'],
  );
  assert.deepEqual(fullOrder, ['p1', 'c1', 'p2', 'c2', 'p3', 'c3']);

  assert.equal(reorderIdsByDrag(fullOrder, 'p1', 'p1'), null);
  assert.equal(reorderIdsByDrag(fullOrder, 'p1', 'not-present'), null);
  assert.equal(reorderIdsByDrag(fullOrder, 'not-present', 'p1'), null);
});

test('reorderIdsByDrag keeps pagination order stable across pages', () => {
  const fullOrder = ['item-1', 'item-2', 'item-3', 'item-4', 'item-5', 'item-6'];
  // Page 2 shows item-4, item-5, item-6; drag item-6 to item-4's slot.
  assert.deepEqual(
    reorderIdsByDrag(fullOrder, 'item-6', 'item-4'),
    ['item-1', 'item-2', 'item-3', 'item-6', 'item-4', 'item-5'],
  );
});
