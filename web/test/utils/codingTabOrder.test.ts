import assert from 'node:assert/strict';
import test from 'node:test';

import {
  buildCodingTabOrder,
  buildPluginCustomTabKey,
  buildPluginPageTabKey,
  isPluginAgentTabKey,
  isPluginCustomTabKey,
  isPluginDynamicTabKey,
  isPluginPageTabKey,
  PLUGIN_PAGE_TAB_PREFIX,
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

test('isPluginCustomTabKey only matches the custom tab prefix', () => {
  assert.equal(isPluginCustomTabKey('tab:demo:notes'), true);
  assert.equal(isPluginCustomTabKey('tab'), false);
  assert.equal(isPluginCustomTabKey('agent:foo'), false);
});

test('isPluginDynamicTabKey matches both plugin tab families', () => {
  assert.equal(isPluginDynamicTabKey('agent:foo'), true);
  assert.equal(isPluginDynamicTabKey('tab:demo:notes'), true);
  assert.equal(isPluginDynamicTabKey('page:demo:notes'), true);
  assert.equal(isPluginDynamicTabKey('opencode'), false);
});

test('isPluginPageTabKey only matches the plugin page tab prefix', () => {
  assert.equal(isPluginPageTabKey('page:demo:notes'), true);
  assert.equal(isPluginPageTabKey('page:'), true);
  assert.equal(isPluginPageTabKey('page'), false);
  assert.equal(isPluginPageTabKey('tab:demo:notes'), false);
  assert.equal(isPluginPageTabKey('agent:foo'), false);
});

test('buildPluginPageTabKey keeps Windows local-path plugin ids CSS-selector safe', () => {
  const key = buildPluginPageTabKey('\\\\?\\D:\\GitHub\\FanDesk\\aitoolbox-plugin', 'notes');

  assert.ok(key.startsWith(PLUGIN_PAGE_TAB_PREFIX));
  assert.equal(key.includes('\\'), false);
  assert.equal(key.includes('"'), false);
  assert.equal(key.includes(' '), false);
});

test('buildPluginPageTabKey keeps slug keys readable and separates pages', () => {
  assert.equal(buildPluginPageTabKey('demo-plugin', 'notes'), 'page:demo-plugin:notes');
  assert.notEqual(
    buildPluginPageTabKey('demo-plugin', 'notes'),
    buildPluginPageTabKey('demo-plugin', 'stats'),
  );
});

test('buildPluginCustomTabKey keeps Windows local-path plugin ids CSS-selector safe', () => {
  const key = buildPluginCustomTabKey('\\\\?\\D:\\GitHub\\FanDesk\\aitoolbox-plugin', 'notes');

  assert.ok(key.startsWith('tab:'));
  assert.equal(key.includes('\\'), false);
  assert.equal(key.includes('"'), false);
});

test('buildPluginCustomTabKey keeps existing slug keys unchanged', () => {
  assert.equal(buildPluginCustomTabKey('demo-plugin', 'notes'), 'tab:demo-plugin:notes');
});

test('buildPluginCustomTabKey separates local-path plugins that differ by one segment', () => {
  const first = buildPluginCustomTabKey('\\\\?\\D:\\GitHub\\FanDesk\\aitoolbox-plugin', 'notes');
  const second = buildPluginCustomTabKey('\\\\?\\D:\\GitHub\\FanDesk\\other-plugin', 'notes');

  assert.notEqual(first, second);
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

test('resolveOrderedCodingSubTabs orders custom workbench tabs with agent tabs', () => {
  const ordered = resolveOrderedCodingSubTabs(
    BUILTIN_TABS,
    [pluginTab('agent:foo'), pluginTab('tab:demo:notes')],
    ['opencode', 'tab:demo:notes', 'agent:foo', 'codex'],
  );

  assert.deepEqual(keysOf(ordered), ['opencode', 'tab:demo:notes', 'agent:foo', 'codex']);
});

test('resolveOrderedCodingSubTabs appends unlisted custom tabs after unlisted agent tabs', () => {
  const ordered = resolveOrderedCodingSubTabs(
    BUILTIN_TABS,
    [pluginTab('agent:foo'), pluginTab('tab:demo:notes')],
    ['opencode', 'claudecode'],
  );

  assert.deepEqual(keysOf(ordered), [
    'opencode',
    'claudecode',
    'agent:foo',
    'tab:demo:notes',
  ]);
});

test('resolveOrderedCodingSubTabs drops stale custom tab keys left in visibleTabs', () => {
  const ordered = resolveOrderedCodingSubTabs(
    BUILTIN_TABS,
    [pluginTab('tab:demo:notes')],
    ['opencode', 'tab:removed:page', 'claudecode'],
  );

  assert.deepEqual(keysOf(ordered), ['opencode', 'claudecode', 'tab:demo:notes']);
});

test('buildCodingTabOrder appends a newly enabled custom tab', () => {
  const order = buildCodingTabOrder(
    ['opencode', 'claudecode'],
    ['agent:foo', 'tab:demo:notes'],
    ['opencode', 'agent:foo', 'claudecode'],
    ['opencode', 'agent:foo', 'claudecode'],
  );

  assert.deepEqual(order, ['opencode', 'agent:foo', 'claudecode', 'tab:demo:notes']);
});

test('buildCodingTabOrder keeps previousOrder while a custom tab is closed or opened', () => {
  const builtin = ['opencode', 'claudecode', 'codex'];
  const previousOrder = ['opencode', 'tab:demo:notes', 'claudecode', 'codex'];
  const visibleTabs = ['opencode', 'tab:demo:notes', 'claudecode'];

  const closed = buildCodingTabOrder(
    builtin,
    ['tab:demo:notes'],
    ['opencode', 'tab:demo:notes', 'claudecode'],
    previousOrder,
  );
  assert.deepEqual(closed, previousOrder);

  const opened = buildCodingTabOrder(
    builtin,
    ['tab:demo:notes'],
    [...visibleTabs, 'codex'],
    previousOrder,
  );
  assert.deepEqual(opened, previousOrder);
});

test('buildCodingTabOrder restores a temporarily disabled custom tab to its slot', () => {
  const builtin = ['opencode', 'claudecode'];
  const visibleTabs = ['opencode', 'tab:demo:notes', 'claudecode'];
  const previousOrder = ['opencode', 'tab:demo:notes', 'claudecode'];

  const whileDisabled = buildCodingTabOrder(builtin, [], visibleTabs, previousOrder);
  assert.deepEqual(whileDisabled, ['opencode', 'claudecode']);

  const reEnabled = buildCodingTabOrder(
    builtin,
    ['tab:demo:notes'],
    visibleTabs,
    whileDisabled,
  );
  assert.deepEqual(reEnabled, ['opencode', 'tab:demo:notes', 'claudecode']);
});

test('rebuildVisibleTabsAfterCodingReorder persists a custom tab dragged between built-ins', () => {
  const visibleTabs = rebuildVisibleTabsAfterCodingReorder(
    ['opencode', 'tab:demo:notes', 'agent:foo', 'claudecode'],
    ['opencode', 'claudecode', 'miniBrowser'],
    ['opencode', 'claudecode'],
    ['agent:foo', 'tab:demo:notes'],
    ['miniBrowser', 'gateway'],
  );

  assert.deepEqual(visibleTabs, [
    'opencode',
    'tab:demo:notes',
    'agent:foo',
    'claudecode',
    'miniBrowser',
  ]);
});

test('rebuildVisibleTabsAfterCodingReorder keeps the slot of a temporarily disabled custom tab', () => {
  const visibleTabs = rebuildVisibleTabsAfterCodingReorder(
    ['opencode', 'tab:demo:notes', 'claudecode'],
    ['opencode', 'tab:old:page', 'claudecode'],
    ['opencode', 'claudecode'],
    ['tab:demo:notes'],
    [],
  );

  assert.deepEqual(visibleTabs, ['opencode', 'tab:demo:notes', 'tab:old:page', 'claudecode']);
});

test('rebuildVisibleTabsAfterCodingReorder preserves custom tab positions while reordering built-ins', () => {
  const visibleTabs = rebuildVisibleTabsAfterCodingReorder(
    ['claudecode', 'opencode', 'tab:demo:notes'],
    ['opencode', 'tab:demo:notes', 'claudecode', 'gateway'],
    ['opencode', 'claudecode'],
    ['tab:demo:notes'],
    ['gateway'],
  );

  assert.deepEqual(visibleTabs, ['claudecode', 'opencode', 'tab:demo:notes', 'gateway']);
});

test('rebuildVisibleTabsAfterCodingToggle does not write unsorted custom tabs into visibleTabs', () => {
  const visibleTabs = rebuildVisibleTabsAfterCodingToggle(
    ['opencode', 'tab:demo:notes', 'claudecode'],
    ['opencode'],
    'claudecode',
    true,
    ['opencode', 'claudecode'],
    ['tab:demo:notes'],
    [],
  );

  assert.deepEqual(visibleTabs, ['opencode', 'claudecode']);
});

test('rebuildVisibleTabsAfterCodingToggle keeps a sorted custom slot while toggling a built-in tab', () => {
  const visibleTabs = rebuildVisibleTabsAfterCodingToggle(
    ['opencode', 'tab:demo:notes', 'claudecode'],
    ['opencode', 'tab:demo:notes'],
    'claudecode',
    true,
    ['opencode', 'claudecode'],
    ['tab:demo:notes'],
    [],
  );

  assert.deepEqual(visibleTabs, ['opencode', 'tab:demo:notes', 'claudecode']);
});

test('resolveOrderedCodingSubTabs orders plugin shortcut tabs and pinned pages by visibleTabs', () => {
  const ordered = resolveOrderedCodingSubTabs(
    [...BUILTIN_TABS, pluginTab('pluginAccounts'), pluginTab('pluginRoutes')],
    [pluginTab('page:demo:notes')],
    ['opencode', 'pluginAccounts', 'page:demo:notes', 'codex', 'pluginRoutes'],
  );

  assert.deepEqual(keysOf(ordered), [
    'opencode',
    'pluginAccounts',
    'page:demo:notes',
    'codex',
    'pluginRoutes',
  ]);
});

test('resolveOrderedCodingSubTabs hides plugin shortcuts that are not in visibleTabs', () => {
  const ordered = resolveOrderedCodingSubTabs(
    [...BUILTIN_TABS, pluginTab('pluginAccounts'), pluginTab('pluginRoutes')],
    [],
    ['opencode', 'claudecode'],
  );

  assert.deepEqual(keysOf(ordered), ['opencode', 'claudecode']);
});

test('buildCodingTabOrder keeps plugin shortcuts and pinned pages in visible order', () => {
  const order = buildCodingTabOrder(
    ['opencode', 'claudecode', 'pluginAccounts', 'pluginRoutes'],
    ['page:demo:notes'],
    ['opencode', 'pluginAccounts', 'page:demo:notes', 'claudecode', 'pluginRoutes'],
  );

  assert.deepEqual(order, [
    'opencode',
    'pluginAccounts',
    'page:demo:notes',
    'claudecode',
    'pluginRoutes',
  ]);
});

test('rebuildVisibleTabsAfterCodingToggle toggles plugin shortcut tabs like built-ins', () => {
  const builtin = ['opencode', 'claudecode', 'pluginAccounts', 'pluginRoutes'];
  const order = ['opencode', 'pluginAccounts', 'claudecode', 'pluginRoutes'];

  const toggledOn = rebuildVisibleTabsAfterCodingToggle(
    order,
    ['opencode', 'claudecode', 'pluginRoutes'],
    'pluginAccounts',
    true,
    builtin,
    [],
    [],
  );
  assert.deepEqual(toggledOn, ['opencode', 'pluginAccounts', 'claudecode', 'pluginRoutes']);

  const toggledOff = rebuildVisibleTabsAfterCodingToggle(
    order,
    ['opencode', 'pluginAccounts', 'claudecode', 'pluginRoutes'],
    'pluginAccounts',
    false,
    builtin,
    [],
    [],
  );
  assert.deepEqual(toggledOff, ['opencode', 'claudecode', 'pluginRoutes']);
});

test('rebuildVisibleTabsAfterCodingReorder persists a pinned page dragged between built-ins', () => {
  const visibleTabs = rebuildVisibleTabsAfterCodingReorder(
    ['opencode', 'page:demo:notes', 'pluginAccounts', 'claudecode'],
    ['opencode', 'pluginAccounts', 'claudecode', 'gateway'],
    ['opencode', 'claudecode', 'pluginAccounts', 'pluginRoutes'],
    ['page:demo:notes'],
    ['gateway'],
  );

  assert.deepEqual(visibleTabs, [
    'opencode',
    'page:demo:notes',
    'pluginAccounts',
    'claudecode',
    'gateway',
  ]);
});

test('rebuildVisibleTabsAfterCodingReorder keeps the slot of a temporarily disabled plugin page', () => {
  const visibleTabs = rebuildVisibleTabsAfterCodingReorder(
    ['opencode', 'pluginAccounts', 'claudecode'],
    ['opencode', 'page:demo:notes', 'pluginAccounts', 'claudecode'],
    ['opencode', 'claudecode', 'pluginAccounts', 'pluginRoutes'],
    [],
    [],
  );

  assert.deepEqual(visibleTabs, [
    'opencode',
    'page:demo:notes',
    'pluginAccounts',
    'claudecode',
  ]);
});

test('rebuildVisibleTabsAfterCodingToggle keeps a temporarily disabled plugin page slot', () => {
  const visibleTabs = rebuildVisibleTabsAfterCodingToggle(
    ['opencode', 'page:demo:notes', 'claudecode'],
    ['opencode', 'page:demo:notes', 'claudecode'],
    'claudecode',
    false,
    ['opencode', 'claudecode'],
    [],
    [],
  );

  assert.deepEqual(visibleTabs, ['opencode', 'page:demo:notes']);
});

test('buildCodingTabOrder restores a temporarily disabled pinned plugin page to its slot', () => {
  const builtin = ['opencode', 'pluginAccounts', 'claudecode'];
  const visibleTabs = ['opencode', 'page:demo:notes', 'pluginAccounts', 'claudecode'];
  const previousOrder = [...visibleTabs];

  const whileDisabled = buildCodingTabOrder(builtin, [], visibleTabs, previousOrder);
  assert.deepEqual(whileDisabled, ['opencode', 'pluginAccounts', 'claudecode']);

  const reEnabled = buildCodingTabOrder(
    builtin,
    ['page:demo:notes'],
    visibleTabs,
    whileDisabled,
  );
  assert.deepEqual(reEnabled, [
    'opencode',
    'page:demo:notes',
    'pluginAccounts',
    'claudecode',
  ]);
});

test('resolveOrderedCodingSubTabs orders plugin and gateway shortcut tabs by visibleTabs', () => {
  const ordered = resolveOrderedCodingSubTabs(
    [
      ...BUILTIN_TABS,
      pluginTab('pluginAccounts'),
      pluginTab('pluginRoutes'),
      pluginTab('pluginPersonas'),
      pluginTab('gatewayStatistics'),
      pluginTab('gatewayRequests'),
    ],
    [],
    [
      'opencode',
      'gatewayStatistics',
      'pluginPersonas',
      'codex',
      'gatewayRequests',
      'pluginAccounts',
    ],
  );

  assert.deepEqual(keysOf(ordered), [
    'opencode',
    'gatewayStatistics',
    'pluginPersonas',
    'codex',
    'gatewayRequests',
    'pluginAccounts',
  ]);
});

test('rebuildVisibleTabsAfterCodingToggle toggles persona and gateway shortcut tabs like built-ins', () => {
  const builtin = [
    'opencode',
    'claudecode',
    'pluginPersonas',
    'gatewayStatistics',
    'gatewayRequests',
  ];
  const order = ['opencode', 'gatewayStatistics', 'claudecode', 'gatewayRequests'];

  const toggledOn = rebuildVisibleTabsAfterCodingToggle(
    order,
    ['opencode', 'claudecode', 'gatewayRequests'],
    'gatewayStatistics',
    true,
    builtin,
    [],
    [],
  );
  assert.deepEqual(toggledOn, [
    'opencode',
    'gatewayStatistics',
    'claudecode',
    'gatewayRequests',
  ]);

  const toggledOff = rebuildVisibleTabsAfterCodingToggle(
    order,
    ['opencode', 'gatewayStatistics', 'claudecode', 'gatewayRequests'],
    'gatewayRequests',
    false,
    builtin,
    [],
    [],
  );
  assert.deepEqual(toggledOff, ['opencode', 'gatewayStatistics', 'claudecode']);
});
