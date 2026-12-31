import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const pageSource = readFileSync(
  new URL(
    '../../../../../features/coding/plugins/pages/PluginsPage.tsx',
    import.meta.url,
  ),
  'utf8',
);

test('sidebar tasks badge counts total task instances instead of enabled-only tasks', () => {
  assert.match(
    pageSource,
    /if \(slotResults\[5\]\.status === 'fulfilled'\) \{\s*setTasksCount\(slotResults\[5\]\.value\.length\);/,
  );
  assert.match(
    pageSource,
    /const tasks = await listPluginTasks\(\);\s*setTasksCount\(tasks\.length\);/,
  );
  assert.equal(/setTasksCount\([^)]*filter\([^)]*enabled/.test(pageSource), false);
  assert.match(pageSource, /total task instance count/);
});

test('installed card create-task requests navigate to the tasks tab with a sequenced pending task', () => {
  assert.match(
    pageSource,
    /import type \{ PendingNewPluginTask \} from '\.\.\/utils\/taskHelpers';/,
  );
  assert.match(
    pageSource,
    /const \[pendingNewTask, setPendingNewTask\] = React\.useState<PendingNewPluginTask \| null>\(null\);/,
  );
  assert.match(pageSource, /const pendingNewTaskSeqRef = React\.useRef\(0\);/);
  assert.match(
    pageSource,
    /const handleCreatePluginTask = React\.useCallback\(\(pluginId: string, taskId: string\) => \{\s*pendingNewTaskSeqRef\.current \+= 1;\s*setPendingNewTask\(\{ pluginId, taskId, seq: pendingNewTaskSeqRef\.current \}\);\s*navigate\(getPluginsPathForTab\('tasks'\)\);\s*\}, \[navigate\]\);/,
  );
  assert.match(
    pageSource,
    /const handlePendingNewTaskConsumed = React\.useCallback\(\(\) => \{\s*setPendingNewTask\(null\);\s*\}, \[\]\);/,
  );
});

test('pending task handoff and handler are passed to installed and tasks views', () => {
  assert.match(
    pageSource,
    /onOpenTab=\{\(pluginId, tabId\) => navigate\(getPluginsWorkbenchPath\(pluginId, tabId\)\)\}\s+onCreateTask=\{handleCreatePluginTask\}/,
  );
  assert.match(
    pageSource,
    /onCountChange=\{setTasksCount\}\s+pendingNewTask=\{pendingNewTask\}\s+onPendingNewTaskConsumed=\{handlePendingNewTaskConsumed\}/,
  );
});

test('plugins page imports UI through the shared gateway and never imports antd directly', () => {
  assert.equal(/from ['"]antd['"]/.test(pageSource), false);
  assert.match(pageSource, /import \{ App, Spin \} from '@\/ui';/);
});

test('sidebar slot refresh is detached from the core shared refresh with its own sequence guard', () => {
  assert.match(pageSource, /const slotRefreshSeqRef = React\.useRef\(0\);/);
  assert.match(
    pageSource,
    /const refreshSidebarSlots = React\.useCallback\(async \(\s*options: Pick<SharedRefreshOptions, 'silent'>,\s*\): Promise<void> => \{\s*const seq = slotRefreshSeqRef\.current \+ 1;\s*slotRefreshSeqRef\.current = seq;\s*const slotResults = await Promise\.allSettled\(\[/,
  );
  assert.match(
    pageSource,
    /if \(seq !== slotRefreshSeqRef\.current\) \{\s*return;\s*\}\s*if \(slotResults\[0\]\.status === 'fulfilled'\)/,
  );

  const executeStart = pageSource.indexOf('const executeSharedRefresh = React.useCallback(');
  const executeEnd = pageSource.indexOf('const runSharedRefresh = React.useMemo(');
  assert.ok(executeStart > 0);
  assert.ok(executeEnd > executeStart);
  const executeBlock = pageSource.slice(executeStart, executeEnd);
  assert.match(executeBlock, /void refreshSidebarSlots\(options\);/);
  const coreResultsIndex = executeBlock.indexOf('const results = await Promise.allSettled([');
  const sidebarSlotsIndex = executeBlock.indexOf('void refreshSidebarSlots(options);');
  assert.ok(coreResultsIndex > 0);
  assert.ok(sidebarSlotsIndex > coreResultsIndex);
  assert.match(
    executeBlock,
    /if \(nextInstalledPlugins\) \{\s*void refreshToolBadgeCounts\(nextInstalledPlugins\);\s*\}\s*\/\/[\s\S]*?void refreshSidebarSlots\(options\);/,
  );
  assert.equal(/await refreshSidebarSlots/.test(executeBlock), false);
  assert.equal(/slotResults/.test(executeBlock), false);
  assert.equal(/Promise\.all\(/.test(executeBlock), false);
  assert.match(
    executeBlock,
    /const results = await Promise\.allSettled\(\[\s*listInstalledPlugins\(\),\s*listPluginAccounts\(\),\s*getPluginMiddlewareStates\(\),\s*getPluginBunStatus\(\),\s*getPluginSettings\(\),\s*listPluginPages\(\),\s*\]\);/,
  );
  assert.equal(/listPluginApiKeys/.test(executeBlock), false);
  assert.equal(/listPluginActions/.test(executeBlock), false);
});
