import assert from 'node:assert/strict';
import test from 'node:test';

import {
  getRightToolbarOrder,
  mergeRightToolbarOrder,
  partitionRightToolbarItems,
  removeCollapsedTab,
  resolveRightToolbarOrder,
  toggleCollapsedTab,
} from '../../utils/toolbarCollapse.ts';

const RIGHT_TOOLBAR_ITEMS = [
  { key: 'ssh' },
  { key: 'wsl' },
  { key: 'skills' },
  { key: 'mcp' },
  { key: 'miniBrowser' },
  { key: 'gateway' },
  { key: 'plugins' },
  { key: 'image' },
];

const keysOf = (items: ReadonlyArray<{ key: string }>) => items.map((item) => item.key);

test('getRightToolbarOrder matches the header toolbar order, with WSL only on Windows', () => {
  assert.deepEqual(getRightToolbarOrder(true), [
    'ssh',
    'wsl',
    'skills',
    'mcp',
    'miniBrowser',
    'gateway',
    'plugins',
    'image',
  ]);
  assert.deepEqual(getRightToolbarOrder(false), [
    'ssh',
    'skills',
    'mcp',
    'miniBrowser',
    'gateway',
    'plugins',
    'image',
  ]);
});

test('resolveRightToolbarOrder falls back to the default order for an empty saved order', () => {
  assert.deepEqual(resolveRightToolbarOrder(true, []), getRightToolbarOrder(true));
  assert.deepEqual(resolveRightToolbarOrder(false, []), getRightToolbarOrder(false));
  assert.deepEqual(resolveRightToolbarOrder(true), getRightToolbarOrder(true));
});

test('resolveRightToolbarOrder keeps a saved order and appends missing keys in default order', () => {
  assert.deepEqual(
    resolveRightToolbarOrder(true, ['gateway', 'skills', 'ssh']),
    ['gateway', 'skills', 'ssh', 'wsl', 'mcp', 'miniBrowser', 'plugins', 'image'],
  );
});

test('resolveRightToolbarOrder filters unknown keys and duplicates', () => {
  assert.deepEqual(
    resolveRightToolbarOrder(false, ['image', 'unknown', 'image', 'wsl', 'plugins']),
    ['image', 'plugins', 'ssh', 'skills', 'mcp', 'miniBrowser', 'gateway'],
  );
});

test('mergeRightToolbarOrder preserves a cross-platform key saved on another OS', () => {
  // Reordering on macOS/Linux must not drop the WSL order saved on Windows.
  assert.deepEqual(
    mergeRightToolbarOrder(
      ['gateway', 'ssh', 'skills', 'mcp', 'miniBrowser', 'plugins', 'image'],
      ['ssh', 'wsl', 'skills'],
      false,
    ),
    ['gateway', 'ssh', 'skills', 'mcp', 'miniBrowser', 'plugins', 'image', 'wsl'],
  );
});

test('mergeRightToolbarOrder keeps the new order and ignores stale platform keys', () => {
  assert.deepEqual(
    mergeRightToolbarOrder(
      ['plugins', 'ssh', 'wsl', 'skills', 'mcp', 'miniBrowser', 'gateway', 'image'],
      ['ssh', 'skills'],
      true,
    ),
    ['plugins', 'ssh', 'wsl', 'skills', 'mcp', 'miniBrowser', 'gateway', 'image'],
  );
});

test('partitionRightToolbarItems pins everything when nothing is collapsed', () => {
  const { collapsed, pinned } = partitionRightToolbarItems(RIGHT_TOOLBAR_ITEMS, []);

  assert.deepEqual(keysOf(collapsed), []);
  assert.deepEqual(keysOf(pinned), keysOf(RIGHT_TOOLBAR_ITEMS));
});

test('partitionRightToolbarItems keeps the original order of both groups', () => {
  const { collapsed, pinned } = partitionRightToolbarItems(RIGHT_TOOLBAR_ITEMS, [
    'gateway',
    'ssh',
    'mcp',
  ]);

  assert.deepEqual(keysOf(collapsed), ['ssh', 'mcp', 'gateway']);
  assert.deepEqual(keysOf(pinned), ['wsl', 'skills', 'miniBrowser', 'plugins', 'image']);
});

test('partitionRightToolbarItems moves every entry into the collapsed group', () => {
  const { collapsed, pinned } = partitionRightToolbarItems(
    RIGHT_TOOLBAR_ITEMS,
    keysOf(RIGHT_TOOLBAR_ITEMS),
  );

  assert.deepEqual(keysOf(collapsed), keysOf(RIGHT_TOOLBAR_ITEMS));
  assert.deepEqual(keysOf(pinned), []);
});

test('partitionRightToolbarItems ignores collapsed keys that are not rendered', () => {
  const { collapsed, pinned } = partitionRightToolbarItems(
    RIGHT_TOOLBAR_ITEMS.slice(0, 2),
    ['miniBrowser', 'plugins'],
  );

  assert.deepEqual(keysOf(collapsed), []);
  assert.deepEqual(keysOf(pinned), ['ssh', 'wsl']);
});

test('toggleCollapsedTab appends missing keys and removes existing keys', () => {
  const collapsed = toggleCollapsedTab([], 'mcp');
  assert.deepEqual(collapsed, ['mcp']);

  const expanded = toggleCollapsedTab(['mcp', 'gateway'], 'mcp');
  assert.deepEqual(expanded, ['gateway']);
});

test('toggleCollapsedTab does not duplicate an existing key', () => {
  assert.deepEqual(toggleCollapsedTab(['mcp'], 'mcp'), []);
  assert.deepEqual(toggleCollapsedTab(['mcp', 'gateway'], 'plugins'), ['mcp', 'gateway', 'plugins']);
});

test('removeCollapsedTab removes only the requested key', () => {
  assert.deepEqual(removeCollapsedTab(['mcp', 'gateway', 'image'], 'gateway'), ['mcp', 'image']);
  assert.deepEqual(removeCollapsedTab(['mcp'], 'plugins'), ['mcp']);
});
