import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const installedSource = readFileSync(
  new URL(
    '../../../../../features/coding/plugins/components/InstalledPluginsView.tsx',
    import.meta.url,
  ),
  'utf8',
);

test('installed view accepts optional onCreateTask and derives creatable tasks from enabled plugins', () => {
  assert.match(
    installedSource,
    /onCreateTask\?: \(pluginId: string, taskId: string\) => void;/,
  );
  assert.match(
    installedSource,
    /import \{ resolveManifestTaskTitle \} from '\.\.\/utils\/taskHelpers';/,
  );
  assert.match(
    installedSource,
    /const creatableTasks = plugin\.enabled && Array\.isArray\(plugin\.tasks\)\s*\?\s*plugin\.tasks\s*:\s*\[\];/,
  );
});

test('single manifest task renders a direct new-task button that calls onCreateTask', () => {
  assert.match(
    installedSource,
    /onCreateTask \? \(\s*creatableTasks\.length === 1 \? \(\s*<button\s+type="button"\s+className=\{styles\.textButton\}\s+onClick=\{\(\) => onCreateTask\(plugin\.id, creatableTasks\[0\]\.id\)\}\s*>\s*<CalendarPlus size=\{14\} aria-hidden="true" \/>\s*<span>\{t\('plugins\.installed\.actions\.newTask'\)\}<\/span>\s*<\/button>/,
  );
});

test('multiple manifest tasks render a dropdown listing localized manifest task titles', () => {
  assert.match(
    installedSource,
    /creatableTasks\.length > 1 \? \(\s*<Dropdown\s+trigger=\{\['click'\]\}\s+menu=\{\{\s*items: creatableTasks\.map\(\(task\) => \(\{\s*key: task\.id,\s*label: resolveManifestTaskTitle\(task, i18n\.language\),\s*\}\)\),\s*onClick: \(\{ key \}\) => onCreateTask\(plugin\.id, key\),\s*\}\}\s*>\s*<button type="button" className=\{styles\.textButton\}>\s*<CalendarPlus size=\{14\} aria-hidden="true" \/>\s*<span>\{t\('plugins\.installed\.actions\.newTask'\)\}<\/span>\s*<\/button>\s*<\/Dropdown>/,
  );
});

test('create-task entry lives inside rowActions after openPage/openTab and keeps stopPropagation', () => {
  const rowActionsIndex = installedSource.indexOf('className={styles.rowActions}');
  const openTabIndex = installedSource.indexOf('onOpenTab(plugin.id, key)');
  const createTaskIndex = installedSource.indexOf("t('plugins.installed.actions.newTask')");
  const permissionIndex = installedSource.indexOf('{hasPermissionEntry ? (');
  assert.ok(rowActionsIndex > 0);
  assert.ok(openTabIndex > rowActionsIndex);
  assert.ok(createTaskIndex > openTabIndex);
  assert.ok(permissionIndex > createTaskIndex);
  assert.match(
    installedSource,
    /className=\{styles\.rowActions\}\s+onClick=\{\(event\) => event\.stopPropagation\(\)\}/,
  );
});

test('installed view imports UI through the shared gateway and never imports antd directly', () => {
  assert.equal(/from ['"]antd['"]/.test(installedSource), false);
  assert.match(installedSource, /import \{ App, Checkbox, Dropdown, Modal, Spin, Tooltip \} from '@\/ui';/);
});

test('installed view skips listPluginTools when no enabled host plugin exists', () => {
  assert.match(
    installedSource,
    /const hasEnabledHostPlugin = React\.useMemo\(\s*\(\) => plugins\.some\(\(plugin\) => \(\s*plugin\.enabled\s*&& \(\s*plugin\.hasProviderEntry\s*\|\| Boolean\(plugin\.contributions\?\.hasHooks\)\s*\|\| \(plugin\.tasks \?\? \[\]\)\.some\(\(task\) => task\.runner === 'host'\)\s*\)\s*\)\),\s*\[plugins\],\s*\);/,
  );
  assert.match(
    installedSource,
    /React\.useEffect\(\(\) => \{\s*if \(loading\) \{\s*return;\s*\}\s*if \(!hasEnabledHostPlugin\) \{\s*setToolsSummary\(null\);\s*return;\s*\}\s*let cancelled = false;\s*void fetchToolsSummary\(\)\.then\(\(summary\) => \{\s*if \(!cancelled\) \{\s*setToolsSummary\(summary\);/,
  );
  const guardIndex = installedSource.indexOf('if (!hasEnabledHostPlugin)');
  const effectToolsCallIndex = installedSource.indexOf('void fetchToolsSummary().then(');
  assert.ok(guardIndex > 0);
  assert.ok(effectToolsCallIndex > guardIndex);
  assert.equal(/void loadTools\(\)/.test(installedSource), false);
});
