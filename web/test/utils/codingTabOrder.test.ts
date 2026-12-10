import assert from 'node:assert/strict';
import test from 'node:test';

import {
  buildCodingTabOrder,
  isPluginAgentTabKey,
  rebuildVisibleTabsAfterCodingReorder,
  rebuildVisibleTabsAfterCodingToggle,
  resolveOrderedCodingSubTabs,
} from '../../utils/codingTabOrder.ts';

const BUILTIN_TABS = [{ key: 'opencode' }, { key: 'claudecode' }, { key: 'codex' }];

const pluginTab = (key: string) => ({ key, label: key });

const keysOf = (tabs: ReadonlyArray<{ key: string }>) => tabs.map((tab) => tab.key);

test('isPluginAgentTabKey only matches the agent tab prefix', () => {
  assert.equal(isPluginAgentTabKey('agent:foo'), true);
  assert.equal(isPluginAgentTabKey('agent'), false);
  assert.equal(isPluginAgentTabKey('opencode'), false);
});

test('resolveOrderedCodingSubTabs appends plugin tabs that have no visible slot', () => {
  const ordered = resolveOrderedCodingSubTabs(
    BUILTIN_TABS,
    [pluginTab('agent:foo')],
    ['opencode', 'claudecode'],
  );

  assert.deepEqual(keysOf(ordered), ['opencode', 'claudecode', 'agent:foo']);
});

test('resolveOrderedCodingSubTabs places sorted plugin tabs between built-in tabs', () => {
  const ordered = resolveOrderedCodingSubTabs(
    BUILTIN_TABS,
    [pluginTab('agent:foo')],
    ['opencode', 'agent:foo', 'codex'],
  );

  assert.deepEqual(keysOf(ordered), ['opencode', 'agent:foo', 'codex']);
});

test('resolveOrderedCodingSubTabs drops stale plugin keys left in visibleTabs', () => {
  const ordered = resolveOrderedCodingSubTabs(
    BUILTIN_TABS,
    [pluginTab('agent:foo')],
    ['opencode', 'agent:removed', 'claudecode'],
  );

  assert.deepEqual(keysOf(ordered), ['opencode', 'claudecode', 'agent:foo']);
});

test('resolveOrderedCodingSubTabs dedupes repeated slots and repeated plugin tabs', () => {
  const ordered = resolveOrderedCodingSubTabs(
    BUILTIN_TABS,
    [pluginTab('agent:foo'), pluginTab('agent:foo')],
    ['opencode', 'agent:foo', 'claudecode', 'opencode'],
  );

  assert.deepEqual(keysOf(ordered), ['opencode', 'agent:foo', 'claudecode']);
});

test('buildCodingTabOrder merges hidden built-ins and active plugins on first build', () => {
  const order = buildCodingTabOrder(
    ['opencode', 'claudecode', 'codex'],
    ['agent:foo'],
    ['opencode', 'codex', 'agent:foo'],
  );

  assert.deepEqual(order, ['opencode', 'claudecode', 'codex', 'agent:foo']);
});

test('buildCodingTabOrder keeps previousOrder while a built-in tab is closed or opened', () => {
  const builtin = ['opencode', 'claudecode', 'codex'];
  const activeAgents = ['agent:foo'];
  const previousOrder = ['opencode', 'agent:foo', 'claudecode', 'codex'];

  const closed = buildCodingTabOrder(
    builtin,
    activeAgents,
    ['opencode', 'agent:foo', 'claudecode'],
    previousOrder,
  );
  assert.deepEqual(closed, previousOrder);

  const opened = buildCodingTabOrder(
    builtin,
    activeAgents,
    ['opencode', 'agent:foo', 'claudecode', 'codex'],
    previousOrder,
  );
  assert.deepEqual(opened, previousOrder);
});

test('buildCodingTabOrder appends a newly enabled plugin tab', () => {
  const order = buildCodingTabOrder(
    ['opencode', 'claudecode'],
    ['agent:new'],
    ['opencode', 'claudecode'],
    ['opencode', 'claudecode'],
  );

  assert.deepEqual(order, ['opencode', 'claudecode', 'agent:new']);
});

test('buildCodingTabOrder restores a temporarily disabled plugin tab to its slot', () => {
  const builtin = ['opencode', 'claudecode'];
  const visibleTabs = ['opencode', 'agent:foo', 'claudecode'];
  const previousOrder = ['opencode', 'agent:foo', 'claudecode'];

  const whileDisabled = buildCodingTabOrder(builtin, [], visibleTabs, previousOrder);
  assert.deepEqual(whileDisabled, ['opencode', 'claudecode']);

  const reEnabled = buildCodingTabOrder(builtin, ['agent:foo'], visibleTabs, whileDisabled);
  assert.deepEqual(reEnabled, ['opencode', 'agent:foo', 'claudecode']);
});

test('rebuildVisibleTabsAfterCodingReorder persists a plugin dragged between built-ins', () => {
  const visibleTabs = rebuildVisibleTabsAfterCodingReorder(
    ['opencode', 'agent:foo', 'claudecode'],
    ['opencode', 'claudecode', 'miniBrowser'],
    ['opencode', 'claudecode'],
    ['agent:foo'],
    ['miniBrowser', 'gateway'],
  );

  assert.deepEqual(visibleTabs, ['opencode', 'agent:foo', 'claudecode', 'miniBrowser']);
});

test('rebuildVisibleTabsAfterCodingReorder keeps the slot of a temporarily disabled plugin', () => {
  const visibleTabs = rebuildVisibleTabsAfterCodingReorder(
    ['opencode', 'agent:foo', 'claudecode'],
    ['opencode', 'agent:old', 'claudecode'],
    ['opencode', 'claudecode'],
    ['agent:foo'],
    [],
  );

  assert.deepEqual(visibleTabs, ['opencode', 'agent:foo', 'agent:old', 'claudecode']);
});

test('rebuildVisibleTabsAfterCodingReorder preserves non-coding keys from another OS', () => {
  const visibleTabs = rebuildVisibleTabsAfterCodingReorder(
    ['claudecode', 'opencode'],
    ['opencode', 'claudecode', 'wsl'],
    ['opencode', 'claudecode'],
    [],
    ['miniBrowser', 'gateway', 'plugins', 'image', 'ssh'],
  );

  assert.deepEqual(visibleTabs, ['claudecode', 'opencode', 'wsl']);
});

test('rebuildVisibleTabsAfterCodingToggle does not write unsorted plugin tabs into visibleTabs', () => {
  const visibleTabs = rebuildVisibleTabsAfterCodingToggle(
    ['opencode', 'agent:foo', 'claudecode'],
    ['opencode'],
    'claudecode',
    true,
    ['opencode', 'claudecode'],
    ['agent:foo'],
    [],
  );

  assert.deepEqual(visibleTabs, ['opencode', 'claudecode']);
});

test('rebuildVisibleTabsAfterCodingToggle keeps sorted plugin slots while toggling a built-in tab', () => {
  const visibleTabs = rebuildVisibleTabsAfterCodingToggle(
    ['opencode', 'agent:foo', 'claudecode'],
    ['opencode', 'agent:foo', 'claudecode'],
    'claudecode',
    false,
    ['opencode', 'claudecode'],
    ['agent:foo'],
    [],
  );

  assert.deepEqual(visibleTabs, ['opencode', 'agent:foo']);
});

test('rebuildVisibleTabsAfterCodingToggle keeps a temporarily disabled plugin slot', () => {
  const visibleTabs = rebuildVisibleTabsAfterCodingToggle(
    ['opencode', 'agent:foo', 'claudecode'],
    ['opencode', 'agent:foo', 'agent:old', 'claudecode'],
    'claudecode',
    true,
    ['opencode', 'claudecode'],
    ['agent:foo'],
    ['miniBrowser'],
  );

  assert.deepEqual(visibleTabs, ['opencode', 'agent:foo', 'agent:old', 'claudecode']);
});
