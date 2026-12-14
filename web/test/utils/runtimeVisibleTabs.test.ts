import assert from 'node:assert/strict';
import test from 'node:test';

import {
  DESKTOP_DEFAULT_VISIBLE_TABS,
  SERVER_DEFAULT_VISIBLE_TABS,
  isDesktopDefaultVisibleTabs,
  resolveVisibleTabsForRuntime,
} from '../../utils/runtimeVisibleTabs.ts';

test('desktop runtime keeps the stored visible tabs unchanged', () => {
  const input = [...DESKTOP_DEFAULT_VISIBLE_TABS];
  const resolved = resolveVisibleTabsForRuntime(input, { defaultHideLocalCliTabs: false });
  assert.deepEqual(resolved, input);
  assert.notEqual(resolved, input);
});

test('server runtime hides local CLI tabs when visible tabs are still the desktop default', () => {
  const resolved = resolveVisibleTabsForRuntime([...DESKTOP_DEFAULT_VISIBLE_TABS], {
    defaultHideLocalCliTabs: true,
  });
  assert.deepEqual(resolved, [...SERVER_DEFAULT_VISIBLE_TABS]);
  assert.equal(resolved.includes('opencode'), false);
  assert.equal(resolved.includes('miniBrowser'), false);
  assert.equal(resolved.includes('ssh'), true);
});

test('user customization wins over the server default view', () => {
  const customized = [...DESKTOP_DEFAULT_VISIBLE_TABS, 'miniBrowser'].filter((key) => key !== 'wsl');
  const resolved = resolveVisibleTabsForRuntime(customized, { defaultHideLocalCliTabs: true });
  assert.deepEqual(resolved, customized);

  const reEnabledCli = [...SERVER_DEFAULT_VISIBLE_TABS, 'codex'];
  assert.deepEqual(
    resolveVisibleTabsForRuntime(reEnabledCli, { defaultHideLocalCliTabs: true }),
    reEnabledCli,
  );
});

test('isDesktopDefaultVisibleTabs checks membership regardless of order', () => {
  assert.equal(isDesktopDefaultVisibleTabs([...DESKTOP_DEFAULT_VISIBLE_TABS].reverse()), true);
  assert.equal(isDesktopDefaultVisibleTabs(SERVER_DEFAULT_VISIBLE_TABS), false);
});
