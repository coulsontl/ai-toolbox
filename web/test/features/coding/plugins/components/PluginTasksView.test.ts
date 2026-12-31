import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const readSource = (relativePath: string) =>
  readFileSync(new URL(relativePath, import.meta.url), 'utf8');

const tasksViewSource = readSource(
  '../../../../../features/coding/plugins/components/PluginTasksView.tsx',
);
const tasksStylesSource = readSource(
  '../../../../../features/coding/plugins/components/PluginTasksView.module.less',
);
const browserModalSource = readSource(
  '../../../../../features/coding/plugins/components/TaskBrowserSessionModal.tsx',
);

const templateRowSource = (() => {
  const start = tasksViewSource.indexOf('const renderTemplateRow = ');
  const end = tasksViewSource.indexOf('const renderScriptRow = ');
  assert.ok(start >= 0 && end > start, 'renderTemplateRow should exist before renderScriptRow');
  return tasksViewSource.slice(start, end);
})();

test('task count callback always reports total instances, not enabled-only count', () => {
  assert.match(
    tasksViewSource,
    /setTasks\(taskResult\.value\);\s*onCountChangeRef\.current\?\.\(taskResult\.value\.length\);/,
  );
  assert.match(
    tasksViewSource,
    /const next = tasks\.map\(\(item\) => \(item\.id === saved\.id \? saved : item\)\);\s*setTasks\(next\);\s*onCountChangeRef\.current\?\.\(next\.length\);/,
  );
  assert.match(
    tasksViewSource,
    /setTasks\(next\);\s*onCountChangeRef\.current\?\.\(next\.length\);\s*\};/,
  );
  assert.equal((tasksViewSource.match(/onCountChangeRef\.current\?\.\(/g) ?? []).length, 3);
  assert.equal(/onCountChangeRef\.current\?\.\([^;]*filter\(/.test(tasksViewSource), false);
});

test('templates and scripts subview counts, filters and summarizes templates plus scripts', () => {
  assert.match(
    tasksViewSource,
    /const filteredManifestTemplates = React\.useMemo\(\(\) => \(\s*filterManifestTaskTemplates\(manifestTemplates, query\)\s*\), \[manifestTemplates, query\]\);/,
  );
  assert.match(
    tasksViewSource,
    /const filteredScripts = React\.useMemo\(\(\) => \(\s*filterTaskScripts\(scripts, query\)\s*\), \[query, scripts\]\);/,
  );
  assert.match(
    tasksViewSource,
    /value: 'scripts',\s*label: t\('plugins\.tasks\.tabs\.scripts'\),\s*count: manifestTemplates\.length \+ scripts\.length,/,
  );
  assert.match(
    tasksViewSource,
    /t\('plugins\.tasks\.summary\.scripts', \{\s*shown: filteredManifestTemplates\.length \+ filteredScripts\.length,\s*total: manifestTemplates\.length \+ scripts\.length,\s*\}\)/,
  );
  assert.match(
    tasksViewSource,
    /const manifestInstanceCountByKey = React\.useMemo\(\(\) => \{[\s\S]*?countManifestTaskInstances\(tasks, template\.plugin\.id, template\.manifestTask\.id\)/,
  );
});

test('template rows render plugin icon, labels, schedule, instance link and create-task action', () => {
  assert.equal(
    tasksViewSource.includes('/^(data:|https?:\\/\\/)/i'),
    true,
    'template icon URLs should match data:/http(s) sources',
  );
  assert.match(tasksViewSource, /TEMPLATE_ICON_URL_PATTERN\.test\(trimmed\) \? trimmed : null;/);
  assert.match(
    templateRowSource,
    /const iconUrl = resolveTemplateIconUrl\(plugin\.icon\);/,
  );
  assert.match(
    templateRowSource,
    /iconUrl \? \(\s*<img className=\{styles\.templateIconImage\} src=\{iconUrl\} alt="" \/>\s*\) : \(\s*<Clock size=\{12\} aria-hidden="true" \/>\s*\)/,
  );
  assert.match(
    templateRowSource,
    /<span className=\{styles\.scriptName\} title=\{template\.title\}>\{template\.title\}<\/span>/,
  );
  assert.match(templateRowSource, /taskSourceLabel\('manifest', t\)/);
  assert.match(templateRowSource, /taskRunnerLabel\(manifestTask\.runner, t\)/);
  assert.match(
    templateRowSource,
    /const pluginName = plugin\.displayName \|\| plugin\.packageName \|\| plugin\.id;/,
  );
  assert.match(
    templateRowSource,
    /const description = \(manifestTask\.description \?\? ''\)\.trim\(\);/,
  );
  assert.match(
    templateRowSource,
    /const metaText = description \? `\$\{pluginName\} · \$\{description\}` : pluginName;/,
  );
  assert.match(
    templateRowSource,
    /<div className=\{styles\.taskMeta\} title=\{metaText\}>\{metaText\}<\/div>/,
  );
  assert.match(
    templateRowSource,
    /formatTaskScheduleSummary\(manifestTask\.defaultSchedule, t\)/,
  );
  assert.match(
    templateRowSource,
    /const instances = manifestInstanceCountByKey\.get\(template\.key\) \?\? 0;/,
  );
  assert.match(
    templateRowSource,
    /onClick=\{\(\) => handleViewTemplateInstances\(template\)\}/,
  );
  assert.match(templateRowSource, /t\('plugins\.tasks\.scripts\.instancesUnit'\)/);
  assert.match(tasksViewSource, /styles\.actionsCell\} \$\{styles\.templateActionsCell\}/);
  assert.match(templateRowSource, /styles\.compactActionButton/);
  assert.match(templateRowSource, /<Plus size=\{13\} aria-hidden="true" \/>/);
  assert.match(templateRowSource, /t\('plugins\.tasks\.actions\.createTask'\)/);
  assert.match(
    templateRowSource,
    /setConfigTarget\(\{\s*kind: 'new-manifest',\s*plugin,\s*manifestTask,\s*\}\)/,
  );
  assert.match(
    tasksViewSource,
    /const handleViewTemplateInstances = \(template: ManifestTaskTemplate\) => \{\s*setSubview\('instances'\);\s*setSourceFilter\('manifest'\);\s*setStatusFilter\('all'\);\s*setQuery\(template\.plugin\.displayName \|\| template\.plugin\.id\);\s*\};/,
  );
});

test('scripts table keeps the big empty state only when both templates and scripts are empty', () => {
  assert.match(
    tasksViewSource,
    /\) : manifestTemplates\.length === 0 && scripts\.length === 0 \? \(/,
  );
  assert.match(
    tasksViewSource,
    /filteredManifestTemplates\.length === 0 && filteredScripts\.length === 0 \? \(\s*<div className=\{styles\.inlineEmpty\}>\{t\('plugins\.tasks\.empty\.filteredScripts'\)\}<\/div>/,
  );
  assert.match(
    tasksViewSource,
    /const filteredTemplateScriptItems = React\.useMemo\(\(\) => \(\s*collectTemplateScriptItems\(\s*filteredManifestTemplates,\s*filteredScripts,\s*taskTemplateSortMode,\s*taskTemplateOrder,\s*\)\s*\), \[/,
  );
  assert.match(
    tasksViewSource,
    /filteredTemplateScriptItems\.map\(\(item\) => \(\s*item\.kind === 'manifest'\s*\? renderTemplateRow\(item\.template(?:, item\.key)?\)\s*: renderScriptRow\(item\.script(?:, item\.key)?\)\s*\)\)/,
  );
  const templateRowsIndex = tasksViewSource.indexOf('renderTemplateRow(item.template');
  const scriptRowsIndex = tasksViewSource.indexOf('renderScriptRow(item.script');
  assert.ok(templateRowsIndex > 0 && scriptRowsIndex > templateRowsIndex);
});

test('pendingNewTask is consumed once per seq when active and cleared even when missing', () => {
  assert.match(tasksViewSource, /pendingNewTask\?: PendingNewPluginTask \| null;/);
  assert.match(tasksViewSource, /onPendingNewTaskConsumed\?: \(\) => void;/);
  assert.match(
    tasksViewSource,
    /const consumedPendingTaskSeqRef = React\.useRef<number \| null>\(null\);/,
  );
  assert.match(
    tasksViewSource,
    /const onPendingNewTaskConsumedRef = React\.useRef\(onPendingNewTaskConsumed\);/,
  );
  assert.match(
    tasksViewSource,
    /if \(!active \|\| !pendingNewTask\) return;\s*if \(consumedPendingTaskSeqRef\.current === pendingNewTask\.seq\) return;\s*consumedPendingTaskSeqRef\.current = pendingNewTask\.seq;/,
  );
  assert.match(
    tasksViewSource,
    /const plugin = installedPlugins\.find\(\(item\) => item\.id === pendingNewTask\.pluginId\);/,
  );
  assert.match(
    tasksViewSource,
    /const manifestTask = plugin\?\.tasks\?\.find\(\(item\) => item\.id === pendingNewTask\.taskId\);/,
  );
  assert.match(
    tasksViewSource,
    /if \(plugin && manifestTask\) \{\s*setSubview\('instances'\);\s*setQuery\(''\);\s*setSourceFilter\('all'\);\s*setStatusFilter\('all'\);\s*setConfigTarget\(\{ kind: 'new-manifest', plugin, manifestTask \}\);\s*\}\s*onPendingNewTaskConsumedRef\.current\?\.\(\);/,
  );
  assert.match(tasksViewSource, /\}, \[active, installedPlugins, pendingNewTask\]\);/);
});

test('template row styles stay compact and use plugin tokens', () => {
  assert.match(
    tasksStylesSource,
    /\.templateIcon\s*\{[\s\S]*?width: 20px;[\s\S]*?height: 20px;[\s\S]*?border-radius: 5px;/,
  );
  assert.match(tasksStylesSource, /\.templateIconImage\s*\{[\s\S]*?object-fit: cover;/);
  assert.match(
    tasksStylesSource,
    /\.templateActionsCell\s*\{[\s\S]*?grid-column: 4 \/ -1;/,
  );
  assert.match(
    tasksStylesSource,
    /\.compactActionButton\s*\{[\s\S]*?min-height: 26px;[\s\S]*?font-size: 11\.5px;/,
  );
});

test('tasks view imports UI through the shared gateway and never uses antd Alert', () => {
  assert.equal(/from ['"]antd['"]/.test(tasksViewSource), false);
  assert.equal(/<Alert\b/.test(tasksViewSource), false);
  assert.match(tasksViewSource, /from '@\/ui'/);
});

test('header offers a CF auto-solve button before notification channels and mounts its modal', () => {
  assert.match(tasksViewSource, /\bShieldCheck,/);
  assert.match(tasksViewSource, /ShieldCheck,\s*Square,/);
  assert.match(tasksViewSource, /import TaskCfSolveModal from '\.\/TaskCfSolveModal';/);
  assert.match(tasksViewSource, /const \[cfSolveOpen, setCfSolveOpen\] = React\.useState\(false\);/);

  const headerActionsStart = tasksViewSource.indexOf('<div className={styles.headerActions}>');
  const headerActionsEnd = tasksViewSource.indexOf('<div className={styles.filterBar}>');
  assert.ok(
    headerActionsStart >= 0 && headerActionsEnd > headerActionsStart,
    'header actions should precede the filter bar',
  );
  const headerActionsSource = tasksViewSource.slice(headerActionsStart, headerActionsEnd);
  assert.match(
    headerActionsSource,
    /<button\s+type="button"\s+className=\{styles\.actionButton\}\s+onClick=\{\(\) => setCfSolveOpen\(true\)\}\s*>\s*<ShieldCheck size=\{14\} aria-hidden="true" \/>\s*<span>\{t\('plugins\.tasks\.actions\.cfSolve'\)\}<\/span>\s*<\/button>/,
  );
  const cfSolveButtonIndex = headerActionsSource.indexOf("t('plugins.tasks.actions.cfSolve')");
  const notifyButtonIndex = headerActionsSource.indexOf("t('plugins.tasks.actions.notify')");
  assert.ok(
    cfSolveButtonIndex >= 0 && notifyButtonIndex > cfSolveButtonIndex,
    'the CF auto-solve button should be rendered before notification channels',
  );
  assert.match(
    tasksViewSource,
    /<TaskCfSolveModal\s+open=\{cfSolveOpen\}\s+onClose=\{\(\) => setCfSolveOpen\(false\)\}\s*\/>/,
  );
});

test('header omits the standalone write-script button while keeping other script entry points', () => {
  const headerActionsStart = tasksViewSource.indexOf('<div className={styles.headerActions}>');
  const headerActionsEnd = tasksViewSource.indexOf('<div className={styles.filterBar}>');
  assert.ok(
    headerActionsStart >= 0 && headerActionsEnd > headerActionsStart,
    'header actions should precede the filter bar',
  );
  const headerActionsSource = tasksViewSource.slice(headerActionsStart, headerActionsEnd);
  assert.equal(headerActionsSource.includes('plugins.tasks.actions.writeScript'), false);
  assert.equal(headerActionsSource.includes('handleWriteScript'), false);
  assert.match(headerActionsSource, /t\('plugins\.tasks\.actions\.notify'\)/);
  assert.match(headerActionsSource, /renderNewTaskControl\('primary'\)/);
  assert.match(headerActionsSource, /t\('plugins\.tasks\.actions\.refresh'\)/);

  assert.match(tasksViewSource, /\bFileCode2,/);
  assert.match(
    tasksViewSource,
    /const handleWriteScript = \(\) => \{\s*setScriptEditorTarget\(null\);\s*setScriptEditorOpen\(true\);\s*\};/,
  );
  assert.match(
    tasksViewSource,
    /key: 'write-new-script',\s*icon: <Plus size=\{14\} aria-hidden="true" \/>,\s*label: t\('plugins\.tasks\.actions\.writeNewScript'\),\s*onClick: handleWriteScript,/,
  );
  assert.equal(
    (tasksViewSource.match(/plugins\.tasks\.actions\.writeScript/g) ?? []).length,
    1,
    'only the scripts empty state should still reference the writeScript label',
  );
  assert.match(
    tasksViewSource,
    /<div className=\{styles\.emptyActions\}>\s*<button\s+type="button"\s+className=\{`\$\{styles\.actionButton\} \$\{styles\.actionButtonPrimary\}`\}\s+onClick=\{handleImportScript\}\s*>\s*<Upload size=\{14\} aria-hidden="true" \/>\s*<span>\{t\('plugins\.tasks\.actions\.importScript'\)\}<\/span>\s*<\/button>\s*<button\s+type="button"\s+className=\{styles\.actionButton\}\s+onClick=\{handleWriteScript\}\s*>\s*<FileCode2 size=\{14\} aria-hidden="true" \/>\s*<span>\{t\('plugins\.tasks\.actions\.writeScript'\)\}<\/span>\s*<\/button>\s*<\/div>/,
  );
});

test('filter bar action buttons align with the 28px filter controls', () => {
  assert.match(
    tasksStylesSource,
    /\.filterBar \.actionButton\s*\{[^}]*min-height: 28px;[^}]*padding: 0 10px;[^}]*\}/,
  );
  assert.match(tasksStylesSource, /\n\.actionButton\s*\{[^}]*min-height: 32px;/);
});

const newTaskControlSource = (() => {
  const start = tasksViewSource.indexOf('const renderNewTaskControl = ');
  const end = tasksViewSource.indexOf('const firstFailure = ');
  assert.ok(start >= 0 && end > start, 'renderNewTaskControl should exist before firstFailure');
  return tasksViewSource.slice(start, end);
})();

test('new-task dropdown renders micro-label group headers with counts and a divider between groups', () => {
  assert.match(newTaskControlSource, /rootClassName=\{styles\.newTaskDropdown\}/);
  assert.match(
    newTaskControlSource,
    /const renderGroupHeader = \(groupLabel: string, count: number\) => \(\s*<span className=\{styles\.newTaskGroupHeader\}>\s*<span>\{groupLabel\}<\/span>\s*<span className=\{styles\.newTaskGroupCount\}>\{count\}<\/span>\s*<\/span>\s*\);/,
  );
  assert.match(
    newTaskControlSource,
    /label: renderGroupHeader\(\s*t\('plugins\.tasks\.actions\.manifestTemplates'\),\s*manifestTemplates\.length,\s*\)/,
  );
  assert.match(
    newTaskControlSource,
    /label: renderGroupHeader\(\s*t\('plugins\.tasks\.actions\.taskScripts'\),\s*enabledScripts\.length,\s*\)/,
  );
  const manifestGroupIndex = newTaskControlSource.indexOf("key: 'manifest-templates'");
  const betweenGroupsDividerIndex = newTaskControlSource.indexOf(
    "if (manifestTemplates.length > 0 && enabledScripts.length > 0) {\n      items.push({ type: 'divider' });\n    }",
  );
  const scriptsGroupIndex = newTaskControlSource.indexOf("key: 'task-scripts'");
  assert.ok(
    manifestGroupIndex >= 0
      && betweenGroupsDividerIndex > manifestGroupIndex
      && scriptsGroupIndex > betweenGroupsDividerIndex,
    'a divider should be inserted between the manifest templates and task scripts groups',
  );
  assert.match(
    tasksStylesSource,
    /\.newTaskGroupHeader\s*\{[^}]*display: flex;[^}]*align-items: center;[^}]*justify-content: space-between;[^}]*padding: 4px 10px 2px;[^}]*color: var\(--pl-text-muted\);[^}]*font-size: 11px;[^}]*font-weight: 600;[^}]*letter-spacing: 0\.02em;[^}]*line-height: 1\.4;[^}]*user-select: none;/,
  );
  assert.match(
    tasksStylesSource,
    /\.newTaskGroupCount\s*\{[^}]*color: var\(--pl-text-secondary\);[^}]*font-size: 11px;[^}]*font-variant-numeric: tabular-nums;/,
  );
});

test('new-task dropdown items render plugin icons, script icons and a plus action', () => {
  assert.match(
    newTaskControlSource,
    /const iconUrl = resolveTemplateIconUrl\(template\.plugin\.icon\);/,
  );
  assert.match(
    newTaskControlSource,
    /<span className=\{styles\.newTaskMenuIcon\} aria-hidden="true">\s*\{iconUrl \? \(\s*<img className=\{styles\.newTaskMenuIconImage\} src=\{iconUrl\} alt="" \/>\s*\) : \(\s*<Clock size=\{14\} aria-hidden="true" \/>\s*\)\}\s*<\/span>/,
  );
  assert.match(
    newTaskControlSource,
    /<span className=\{styles\.newTaskMenuItem\}>\s*<span className=\{styles\.newTaskMenuIcon\} aria-hidden="true">/,
  );
  assert.match(newTaskControlSource, /<span className=\{styles\.newTaskMenuLabel\} title=\{template\.title\}>/);
  assert.match(
    newTaskControlSource,
    /className=\{`\$\{styles\.newTaskMenuIcon\} \$\{styles\.newTaskMenuIconScript\}`\}\s*aria-hidden="true"\s*>\s*<FileCode2 size=\{14\} aria-hidden="true" \/>/,
  );
  assert.match(newTaskControlSource, /<span className=\{styles\.newTaskMenuLabel\} title=\{script\.name\}>/);
  assert.match(
    newTaskControlSource,
    /key: 'write-new-script',\s*icon: <Plus size=\{14\} aria-hidden="true" \/>,\s*label: t\('plugins\.tasks\.actions\.writeNewScript'\),/,
  );
  assert.match(
    tasksStylesSource,
    /\.newTaskMenuItem\s*\{[^}]*display: flex;[^}]*align-items: center;[^}]*gap: 8px;[^}]*color: var\(--pl-text-primary\);[^}]*font-size: 13px;/,
  );
  assert.match(
    tasksStylesSource,
    /\.newTaskMenuIcon\s*\{[^}]*width: 16px;[^}]*height: 16px;[^}]*border-radius: 4px;/,
  );
  assert.match(tasksStylesSource, /\.newTaskMenuIconImage\s*\{[^}]*object-fit: cover;/);
  assert.match(tasksStylesSource, /\.newTaskMenuIconScript\s*\{[^}]*color: var\(--pl-text-muted\);/);
  assert.match(
    tasksStylesSource,
    /\.newTaskMenuLabel\s*\{[^}]*overflow: hidden;[^}]*text-overflow: ellipsis;[^}]*white-space: nowrap;/,
  );
});

test('new-task dropdown portal mounts plugin theme tokens and flattens antd group indentation', () => {
  assert.match(tasksStylesSource, /@import '\.\.\/styles\/pluginTheme\.less';/);
  assert.match(
    tasksStylesSource,
    /\.newTaskDropdown\s*\{\s*\.pluginThemeLight\(\);/,
  );
  assert.match(
    tasksStylesSource,
    /:global\(\[data-theme='dark'\]\) \.newTaskDropdown\s*\{\s*\.pluginThemeDark\(\);\s*\}/,
  );
  assert.match(
    tasksStylesSource,
    /\.newTaskDropdown\s*\{[\s\S]*?:global\(\.ant-dropdown-menu\)\s*\{[^}]*background: var\(--color-bg-dialog\);/,
  );
  assert.match(
    tasksStylesSource,
    /:global\(\.ant-dropdown-menu \.ant-dropdown-menu-item-group-title\)\s*\{\s*padding: 0;/,
  );
  assert.match(
    tasksStylesSource,
    /:global\(\.ant-dropdown-menu \.ant-dropdown-menu-item-group-list\)\s*\{\s*margin: 0;/,
  );
  assert.match(
    tasksStylesSource,
    /:global\(\.ant-dropdown-menu \.ant-dropdown-menu-item\)\s*\{[^}]*padding: 5px 10px;/,
  );
  for (const className of [
    'newTaskDropdown',
    'newTaskGroupHeader',
    'newTaskGroupCount',
    'newTaskMenuItem',
    'newTaskMenuIcon',
    'newTaskMenuIconScript',
    'newTaskMenuIconImage',
    'newTaskMenuLabel',
  ]) {
    assert.match(
      tasksViewSource,
      new RegExp(`styles\\.${className}\\b`),
      `styles.${className} should be referenced by the component`,
    );
    assert.match(
      tasksStylesSource,
      new RegExp(`\\.${className}\\b`),
      `.${className} should be defined in the stylesheet`,
    );
  }
});

test('task lists load persisted sort state and expose the reorder toggle and bar', () => {
  assert.match(tasksViewSource, /getPluginSettings\(\)/);
  assert.match(
    tasksViewSource,
    /const taskSortSeqAtStart = taskSortRequestSeqRef\.current;\s*const taskTemplateSortSeqAtStart = taskTemplateSortRequestSeqRef\.current;\s*const \[taskResult, scriptResult, settingsResult\] = await Promise\.allSettled\(\[/,
  );
  assert.match(
    tasksViewSource,
    /const settings = settingsResult\.value;\s*if \(\s*taskSortSeqAtStart === taskSortRequestSeqRef\.current\s*&& !taskSortSavingRef\.current\s*\) \{\s*setTaskSortMode\(normalizeTaskListSortMode\(settings\.taskSortMode\)\);\s*setTaskOrder\(normalizePluginOrderIds\(settings\.taskOrder\)\);\s*\}/,
  );
  assert.match(
    tasksViewSource,
    /if \(\s*taskTemplateSortSeqAtStart === taskTemplateSortRequestSeqRef\.current\s*&& !taskTemplateSortSavingRef\.current\s*\) \{\s*setTaskTemplateSortMode\(normalizeTaskListSortMode\(settings\.taskTemplateSortMode\)\);\s*setTaskTemplateOrder\(normalizePluginOrderIds\(settings\.taskTemplateOrder\)\);\s*\}/,
  );
  assert.match(tasksViewSource, /taskSortSeqAtStart === taskSortRequestSeqRef\.current/);
  assert.match(tasksViewSource, /!taskSortSavingRef\.current/);
  assert.match(tasksViewSource, /taskTemplateSortSeqAtStart === taskTemplateSortRequestSeqRef\.current/);
  assert.match(tasksViewSource, /!taskTemplateSortSavingRef\.current/);
  assert.match(tasksViewSource, /aria-pressed=\{reorderMode\}/);
  assert.match(tasksViewSource, /disabled=\{!canReorder\}/);
  assert.match(
    tasksViewSource,
    /<Tooltip title=\{canReorder \? undefined : t\('plugins\.tasks\.sort\.disabledHint'\)\}>/,
  );
  assert.match(tasksViewSource, /t\('plugins\.tasks\.sort\.action'\)/);
  assert.match(tasksViewSource, /t\('plugins\.tasks\.sort\.done'\)/);
  assert.match(tasksViewSource, /t\('plugins\.tasks\.sort\.reorderBarHint'\)/);
  assert.match(tasksViewSource, /t\('plugins\.tasks\.sort\.resetDefault'\)/);
  assert.match(tasksViewSource, /t\('plugins\.tasks\.sort\.dragHandleLabel'\)/);
  assert.match(tasksViewSource, /t\('plugins\.tasks\.sort\.saveFailed', \{ error: formatPluginError\(error\) \}\)/);
  assert.match(tasksViewSource, /t\('plugins\.tasks\.sort\.reorderFailed', \{ error: formatPluginError\(error\) \}\)/);
  assert.match(tasksViewSource, /styles\.reorderBar\b/);
  assert.match(tasksViewSource, /styles\.reorderBarHint\b/);
  assert.match(tasksViewSource, /styles\.actionButtonActive\b/);
  assert.match(tasksViewSource, /currentSortMode === 'custom'/);
  assert.match(
    tasksViewSource,
    /if \(!active\) \{\s*setInstancesReorderMode\(false\);\s*setScriptsReorderMode\(false\);\s*return;\s*\}/,
  );
  assert.ok(
    (tasksViewSource.match(/setInstancesReorderMode\(false\);\s*setScriptsReorderMode\(false\);/g) ?? [])
      .length >= 2,
    'subview switching and inactive state should exit both reorder modes',
  );
  assert.match(
    tasksViewSource,
    /\{showReorderControls \? \(\s*<div\s+className=\{styles\.reorderBar\}/,
  );
});

test('drag reorder mounts dnd kit only in reorder mode and persists full-list order', () => {
  assert.match(tasksViewSource, /DndContext,/);
  assert.match(tasksViewSource, /SortableContext,/);
  assert.match(tasksViewSource, /useSortable\(/);
  assert.match(tasksViewSource, /const SortableTaskRow: React\.FC<SortableTaskRowProps> = /);
  assert.match(
    tasksViewSource,
    /disabled: \{ draggable: !draggable, droppable: !draggable \}/,
  );
  assert.match(
    tasksViewSource,
    /ref=\{setActivatorNodeRef\}[\s\S]*?className=\{styles\.rowDragHandle\}[\s\S]*?onClick=\{\(event\) => event\.stopPropagation\(\)\}/,
  );
  assert.match(tasksViewSource, /<GripVertical size=\{14\} aria-hidden="true" \/>/);
  assert.equal((tasksViewSource.match(/<DndContext/g) ?? []).length, 2);
  assert.equal((tasksViewSource.match(/<SortableContext/g) ?? []).length, 2);
  assert.match(tasksViewSource, /: showReorderControls \? \(\s*<DndContext/);

  assert.match(
    tasksViewSource,
    /const fullOrderedIds = sortTaskInstances\(tasks, taskSortMode, taskOrder\)\s*\.map\(\(task\) => task\.id\);/,
  );
  assert.match(
    tasksViewSource,
    /const fullOrderedIds = collectTemplateScriptItems\(\s*manifestTemplates,\s*scripts,\s*taskTemplateSortMode,\s*taskTemplateOrder,\s*\)\.map\(\(item\) => item\.key\);/,
  );
  assert.match(
    tasksViewSource,
    /const nextOrder = reorderIdsByDrag\(fullOrderedIds, String\(dragged\.id\), String\(over\.id\)\);/,
  );
  assert.match(tasksViewSource, /setPluginTaskSort\(\{ sortMode: 'custom', order: nextOrder \}\)/);
  assert.match(tasksViewSource, /setPluginTaskTemplateSort\(\{ sortMode: 'custom', order: nextOrder \}\)/);
  assert.match(tasksViewSource, /setPluginTaskSort\(\{ sortMode: 'default', order: \[\] \}\)/);
  assert.match(
    tasksViewSource,
    /setPluginTaskTemplateSort\(\{ sortMode: 'default', order: \[\] \}\)/,
  );
  assert.match(
    tasksViewSource,
    /const orderedFilteredTasks = React\.useMemo\(\(\) => \(\s*sortTaskInstances\(filteredTasks, taskSortMode, taskOrder\)\s*\), \[filteredTasks, taskOrder, taskSortMode\]\);/,
  );
  assert.match(
    tasksViewSource,
    /orderedFilteredTasks\.map\(\(task\) => renderTaskRow\(task, task\.id\)\)/,
  );
  assert.match(
    tasksViewSource,
    /items=\{filteredTemplateScriptItems\.map\(\(item\) => item\.key\)\}/,
  );
  assert.match(
    tasksViewSource,
    /rowId=\{manifestTaskItemKey\(plugin\.id, manifestTask\.id\)\}/,
  );
  assert.match(tasksViewSource, /rowId=\{scriptTaskItemKey\(script\.id\)\}/);
});

test('sortable task tables add the drag column grid and template actions span override', () => {
  assert.match(
    tasksViewSource,
    /buildTaskInstancesTableGridLayout\(showReorderControls, taskInstanceColumnWidths\)/,
  );
  assert.match(
    tasksViewSource,
    /buildTaskScriptsTableGridLayout\(showReorderControls, taskScriptColumnWidths\)/,
  );
  assert.match(
    tasksViewSource,
    /<div className=\{styles\.taskTableHeader\} style=\{instancesGridStyle\}>/,
  );
  assert.match(
    tasksViewSource,
    /<div className=\{styles\.scriptTableHeader\} style=\{scriptsGridStyle\}>/,
  );
  assert.match(
    tasksViewSource,
    /rowClassName=\{styles\.taskTableRow\}\s*rowStyle=\{instancesGridStyle\}/,
  );
  assert.match(
    tasksViewSource,
    /rowClassName=\{styles\.scriptTableRow\}\s*rowStyle=\{scriptsGridStyle\}/,
  );
  assert.match(
    tasksViewSource,
    /style=\{\{\s*\.\.\.rowStyle,\s*transform: CSS\.Transform\.toString\(transform\),\s*transition,\s*\}\}/,
  );
  assert.match(
    tasksViewSource,
    /<div className=\{styles\.taskTableRow\} style=\{instancesGridStyle\} key=\{task\.id\}>/,
  );
  assert.match(
    tasksViewSource,
    /<div className=\{styles\.scriptTableRow\} style=\{scriptsGridStyle\} key=\{`manifest:\$\{template\.key\}`\}>/,
  );
  assert.match(
    tasksViewSource,
    /<div className=\{styles\.scriptTableRow\} style=\{scriptsGridStyle\} key=\{script\.id\}>/,
  );
  assert.doesNotMatch(tasksViewSource, /styles\.taskTableHeaderSortable/);
  assert.doesNotMatch(tasksViewSource, /styles\.taskTableRowSortable/);
  assert.doesNotMatch(tasksViewSource, /styles\.scriptTableHeaderSortable/);
  assert.doesNotMatch(tasksViewSource, /styles\.scriptTableRowSortable/);
  assert.doesNotMatch(tasksStylesSource, /\.taskTableHeaderSortable/);
  assert.doesNotMatch(tasksStylesSource, /\.taskTableRowSortable/);
  assert.doesNotMatch(tasksStylesSource, /\.scriptTableHeaderSortable/);
  assert.doesNotMatch(tasksStylesSource, /\.scriptTableRowSortable/);
  assert.match(tasksViewSource, /styles\.templateActionsCellSortable/);
  assert.match(tasksViewSource, /styles\.tableRowDragging/);
  assert.match(tasksViewSource, /styles\.rowDragHandle/);

  assert.match(
    tasksStylesSource,
    /\.templateActionsCellSortable\s*\{[\s\S]*?grid-column: 5 \/ -1;/,
  );
  assert.match(
    tasksStylesSource,
    /\.taskTableRow\.tableRowDragging,\s*\.taskTableRow\.tableRowDragging:hover,\s*\.scriptTableRow\.tableRowDragging,\s*\.scriptTableRow\.tableRowDragging:hover\s*\{/,
  );
  assert.match(
    tasksStylesSource,
    /\.rowDragHandle\s*\{[\s\S]*?width: 28px;[\s\S]*?height: 28px;[\s\S]*?cursor: grab;[\s\S]*?touch-action: none;/,
  );
  assert.match(tasksStylesSource, /\.reorderBar\s*\{/);
  assert.match(tasksStylesSource, /\.reorderBarHint\s*\{/);
  assert.match(tasksStylesSource, /\.reorderBarActions\s*\{/);
  assert.match(tasksStylesSource, /\.actionButtonActive\s*\{/);
  assert.match(tasksStylesSource, /\.sortButtonWrap\s*\{/);
});

test('tasks sort i18n keys exist in both locales with matching structure', () => {
  const zh = JSON.parse(readSource('../../../../../i18n/locales/zh-CN.json'));
  const en = JSON.parse(readSource('../../../../../i18n/locales/en-US.json'));
  const zhSort = zh.plugins.tasks.sort;
  const enSort = en.plugins.tasks.sort;
  assert.deepEqual(Object.keys(zhSort).sort(), Object.keys(enSort).sort());
  for (const key of [
    'action',
    'done',
    'reorderBarHint',
    'resetDefault',
    'saveFailed',
    'reorderFailed',
    'disabledHint',
    'dragHandleLabel',
  ]) {
    assert.equal(typeof zhSort[key], 'string');
    assert.equal(typeof enSort[key], 'string');
  }
});

test('task rows show compact non-default proxy badges with warning state for unavailable profiles', () => {
  assert.match(tasksViewSource, /\bTriangleAlert,/);
  assert.match(
    tasksViewSource,
    /import \{ useProxyProfiles \} from '@\/features\/settings\/hooks\/useProxyProfiles';/,
  );
  assert.match(tasksViewSource, /const \{\s*profiles: proxyProfiles,\s*loading: proxyProfilesLoading,\s*loadFailed: proxyProfilesLoadFailed,\s*\} = useProxyProfiles\(active\);/);
  assert.match(tasksViewSource, /\bformatTaskProxyBadge,/);
  assert.match(
    tasksViewSource,
    /const taskProxyBadgeLabels = React\.useMemo\(\(\) => \(\{\s*direct: t\('plugins\.channelProxy\.modeDirect'\),\s*system: t\('plugins\.channelProxy\.modeSystem'\),\s*profile: \(name: string\) => t\('plugins\.tasks\.table\.proxyProfile', \{ name \}\),\s*missingProfile: t\('plugins\.tasks\.table\.proxyMissing'\),\s*\}\), \[t\]\);/,
  );
  assert.match(
    tasksViewSource,
    /const proxyBadge = formatTaskProxyBadge\(\s*task\.proxySelection,\s*proxyProfiles,\s*taskProxyBadgeLabels,\s*\{\s*profilesUnavailable: proxyProfilesLoading \|\| proxyProfilesLoadFailed,\s*profilesLoading: proxyProfilesLoading,\s*\},\s*\);/,
  );
  assert.match(
    tasksViewSource,
    /\{proxyBadge \? \(\s*<span\s+className=\{`\$\{styles\.proxyPill\}\$\{proxyBadge\.warning \? ` \$\{styles\.proxyPillWarning\}` : ''\}`\}\s+title=\{proxyBadge\.label\}\s*>\s*\{proxyBadge\.warning \? <TriangleAlert size=\{11\} aria-hidden="true" \/> : null\}\s*<span className=\{styles\.proxyPillText\}>\{proxyBadge\.label\}<\/span>\s*<\/span>\s*\) : null\}/,
  );
  assert.match(
    tasksStylesSource,
    /\.proxyPill\s*\{[^}]*display: inline-flex;[^}]*max-width: 160px;[^}]*border: 1px solid var\(--pl-border\);[^}]*background: var\(--pl-surface-raised\);[^}]*color: var\(--pl-text-secondary\);[^}]*font-size: 10px;/,
  );
  assert.match(
    tasksStylesSource,
    /\.proxyPillWarning\s*\{[^}]*border-color: var\(--pl-warning-border\);[^}]*background: var\(--pl-warning-bg\);[^}]*color: var\(--pl-warning\);/,
  );
  assert.match(
    tasksStylesSource,
    /\.proxyPillText\s*\{[^}]*overflow: hidden;[^}]*text-overflow: ellipsis;[^}]*white-space: nowrap;/,
  );
});

test('proxy badges treat loading and failed profile pools as unavailable instead of missing', () => {
  assert.match(
    tasksViewSource,
    /const proxyBadge = formatTaskProxyBadge\(\s*task\.proxySelection,\s*proxyProfiles,\s*taskProxyBadgeLabels,\s*\{\s*profilesUnavailable: proxyProfilesLoading \|\| proxyProfilesLoadFailed,\s*profilesLoading: proxyProfilesLoading,\s*\},\s*\);/,
  );
  assert.ok(
    tasksViewSource.indexOf('loading: proxyProfilesLoading,') > 0,
    'the loading flag from useProxyProfiles should be wired into the badge options',
  );
  assert.ok(
    tasksViewSource.indexOf('loadFailed: proxyProfilesLoadFailed,') > 0,
    'the loadFailed flag from useProxyProfiles should be wired into the badge options',
  );
});

test('task browser capture actions are wired to modal and event on desktop and web', () => {
  assert.match(
    tasksViewSource,
    /import \{ isWebRuntime \} from '@\/platform\/runtimeCapabilities';/,
  );
  assert.match(tasksViewSource, /const desktopRuntime = !isWebRuntime\(\);/);
  assert.match(tasksViewSource, /openPluginTaskBrowser\(task\.id\)/);
  assert.match(tasksViewSource, /<Globe size=\{14\} aria-hidden="true" \/>/);
  assert.match(tasksViewSource, /runPluginTaskAction\(task\.id, 'check_status'\)/);
  assert.match(tasksViewSource, /clearPluginTaskBrowser\(task\.id\)/);
  assert.match(
    tasksViewSource,
    /listen<TaskBrowserChangedPayload>\('plugin-tasks-browser-changed'/,
  );
  assert.match(tasksViewSource, /label: t\('plugins\.tasks\.actions\.deleteTask'\)/);
  assert.equal(tasksViewSource.includes('plugins.tasks.actions.deleteManifest'), false);
  assert.match(
    tasksViewSource,
    /<TaskBrowserSessionModal\s+open=\{Boolean\(browserModal\)\}\s+taskId=\{browserModal\?\.taskId \?\? null\}\s+taskName=\{browserModal\?\.taskName\}\s+webMode=\{Boolean\(browserModal\?\.webMode\)\}\s+siteUrl=\{browserModal\?\.siteUrl \?\? null\}\s+refreshActionId=\{browserModal\?\.refreshActionId \?\? null\}/,
  );
});

test('task browser globe button and menu entry render on desktop and web, clear-browser stays desktop-only', () => {
  assert.match(
    tasksViewSource,
    /\bresolveTaskBrowserEntryUrl,/,
  );
  assert.match(
    tasksViewSource,
    /const supportsBrowser = taskSupportsBrowserCapture\(task, scripts, installedPlugins\);/,
  );
  assert.equal(
    (tasksViewSource.match(/const supportsBrowser = taskSupportsBrowserCapture\(task, scripts, installedPlugins\);/g) ?? []).length,
    2,
    'both the menu and row renderer should resolve supportsBrowser without a desktop gate',
  );
  assert.match(
    tasksViewSource,
    /const supportsDesktopBrowser = desktopRuntime && supportsBrowser;/,
  );
  // Row icon button: visible on both runtimes, desktop opens the built-in browser.
  assert.match(
    tasksViewSource,
    /\{supportsBrowser \? \(\s*<Tooltip\s+title=\{desktopRuntime\s+\? t\('plugins\.tasks\.actions\.browserLogin'\)\s+: t\('plugins\.tasks\.actions\.webManualCheckin'\)\}/,
  );
  assert.match(
    tasksViewSource,
    /aria-label=\{desktopRuntime\s+\? t\('plugins\.tasks\.actions\.browserLogin'\)\s+: t\('plugins\.tasks\.actions\.webManualCheckin'\)\}/,
  );
  assert.match(
    tasksViewSource,
    /onClick=\{desktopRuntime\s+\? \(\) => void handleOpenBrowser\(task\)\s+: \(\) => handleOpenWebBrowser\(task\)\}/,
  );
  // Menu: browser-login on both runtimes, clear-browser gated to desktop.
  assert.match(
    tasksViewSource,
    /key: 'browser-login',\s*icon: <Globe size=\{13\} aria-hidden="true" \/>,\s*label: desktopRuntime\s+\? t\('plugins\.tasks\.actions\.browserLogin'\)\s+: t\('plugins\.tasks\.actions\.webManualCheckin'\),\s*onClick: desktopRuntime\s+\? \(\) => void handleOpenBrowser\(task\)\s+: \(\) => handleOpenWebBrowser\(task\),/,
  );
  assert.match(
    tasksViewSource,
    /if \(supportsDesktopBrowser\) \{\s*items\.push\(\{\s*key: 'clear-browser',/,
  );
  assert.match(
    tasksViewSource,
    /key: 'check-status',\s*icon: <RefreshCw size=\{13\} aria-hidden="true" \/>,\s*label: t\('plugins\.tasks\.actions\.checkStatus'\),/,
  );
});

test('web manual check-in opens the resolved site synchronously and opens the web modal', () => {
  assert.match(
    tasksViewSource,
    /const handleOpenWebBrowser = \(task: PluginTaskView\) => \{\s*const siteUrl = resolveTaskBrowserEntryUrl\(task, scripts, installedPlugins\);\s*if \(!siteUrl\) \{\s*message\.error\(t\('plugins\.tasks\.browser\.webMissingUrl'\)\);\s*return;\s*\}\s*window\.open\(siteUrl, '_blank', 'noopener,noreferrer'\);\s*setBrowserModal\(\{\s*taskId: task\.id,\s*taskName: task\.name,\s*webMode: true,\s*siteUrl,\s*refreshActionId: taskHasAction\(task, 'check_status', scripts, installedPlugins\)\s*\? 'check_status'\s*: null,\s*\}\);\s*\};/,
  );
  assert.match(
    tasksViewSource,
    /const \[browserModal, setBrowserModal\] = React\.useState<\{\s*taskId: string;\s*taskName: string;\s*webMode\?: boolean;\s*siteUrl\?: string \| null;\s*refreshActionId\?: string \| null;\s*\} \| null>\(null\);/,
  );
});

test('web modal onCaptured toasts success and reloads without duplicating error toasts', () => {
  const onCapturedStart = tasksViewSource.indexOf('onCaptured={(result) => {');
  const onCapturedEnd = tasksViewSource.indexOf('}}', onCapturedStart);
  assert.ok(onCapturedStart >= 0 && onCapturedEnd > onCapturedStart);
  const onCapturedSource = tasksViewSource.slice(onCapturedStart, onCapturedEnd + 2);
  assert.match(
    onCapturedSource,
    /setTasks\(\(current\) => current\.map\(\(item\) => \(\s*item\.id === result\.task\.id \? result\.task : item\s*\)\)\);/,
  );
  assert.match(
    onCapturedSource,
    /if \(browserModal\?\.webMode\) \{\s*if \(result\.outcome\.success\) \{\s*message\.success\(\s*result\.outcome\.message \|\| t\('plugins\.tasks\.toast\.checkStatusSuccess'\),\s*\);\s*\}\s*void loadAll\(true\);\s*\}/,
  );
  assert.equal(
    onCapturedSource.includes('message.error'),
    false,
    'web mode failures are shown inside the modal, not as a duplicate toast',
  );
});

test('TaskBrowserSessionModal web mode skips Tauri events and IPC and runs the refresh action', () => {
  assert.match(browserModalSource, /webMode\?: boolean;/);
  assert.match(browserModalSource, /siteUrl\?: string \| null;/);
  assert.match(browserModalSource, /refreshActionId\?: string \| null;/);
  assert.match(
    browserModalSource,
    /if \(webMode \|\| !open \|\| !taskId\) return undefined;/,
  );
  assert.match(browserModalSource, /\}, \[open, taskId, webMode\]\);/);
  assert.match(browserModalSource, /t\('plugins\.tasks\.browser\.webSessionTitleWithTask', \{ name: taskName \}\)/);
  assert.match(browserModalSource, /t\('plugins\.tasks\.browser\.webSessionTitle'\)/);
  assert.match(browserModalSource, /t\('plugins\.tasks\.browser\.webNoticeTitle'\)/);
  assert.match(browserModalSource, /t\('plugins\.tasks\.browser\.webNoticeDescription'\)/);
  assert.match(browserModalSource, /t\('plugins\.tasks\.browser\.webRefreshStatus'\)/);
  assert.match(browserModalSource, /t\('plugins\.tasks\.browser\.webReopenSite'\)/);
  assert.match(browserModalSource, /t\('plugins\.tasks\.browser\.webClose'\)/);
  assert.match(
    browserModalSource,
    /const result = refreshActionId\s*\? await runPluginTaskAction\(taskId, refreshActionId\)\s*: await runPluginTask\(taskId\);/,
  );
  assert.match(
    browserModalSource,
    /await onCaptured\?\.\(result\);\s*if \(result\.outcome\.success\) \{\s*onClose\(\);\s*\} else \{\s*setError\(\s*result\.outcome\.error\s*\|\| result\.outcome\.message\s*\|\| t\('plugins\.tasks\.toast\.checkStatusFailed'\),\s*\);/,
  );
  assert.match(
    browserModalSource,
    /\} catch \(refreshError\) \{\s*setError\(formatPluginError\(refreshError\)\);/,
  );
  assert.match(
    browserModalSource,
    /const handleWebReopenSite = \(\) => \{\s*if \(!siteUrl\) return;\s*window\.open\(siteUrl, '_blank', 'noopener,noreferrer'\);\s*\};/,
  );
  assert.match(
    browserModalSource,
    /disabled=\{!siteUrl \|\| Boolean\(busyAction\)\}/,
  );
  assert.match(
    browserModalSource,
    /disabled=\{Boolean\(busyAction\)\}\s+icon=\{<X size=\{13\} aria-hidden="true" \/>\}\s+onClick=\{onClose\}\s+>\s+\{t\('plugins\.tasks\.browser\.webClose'\)\}/,
    'the web close button must stay disabled while a refresh is in flight',
  );
  assert.match(
    browserModalSource,
    /className=\{`\$\{styles\.browserModalSecondaryActions\} \$\{styles\.browserModalSecondaryActionsWeb\}`\}/,
    'web secondary actions align left with the primary action',
  );
  assert.equal(/from ['"]antd['"]/.test(browserModalSource), false);
  assert.equal(/<Alert\b/.test(browserModalSource), false);
  assert.match(browserModalSource, /from '@\/ui'/);
});

test('task browser i18n keys exist in both locales with matching structure', () => {
  const zh = JSON.parse(readSource('../../../../../i18n/locales/zh-CN.json'));
  const en = JSON.parse(readSource('../../../../../i18n/locales/en-US.json'));
  const zhBrowser = zh.plugins.tasks.browser;
  const enBrowser = en.plugins.tasks.browser;
  assert.deepEqual(Object.keys(zhBrowser).sort(), Object.keys(enBrowser).sort());
  for (const key of [
    'sessionTitle',
    'sessionTitleWithTask',
    'sessionNoticeTitle',
    'sessionNoticeDescription',
    'syncStatus',
    'syncCheckin',
    'syncCookieOnly',
    'focusWindow',
    'closeOnly',
    'actionFailed',
    'clearConfirmTitle',
    'clearConfirmContent',
    'cleared',
    'clearFailed',
    'unsupported',
    'webSessionTitle',
    'webSessionTitleWithTask',
    'webNoticeTitle',
    'webNoticeDescription',
    'webRefreshStatus',
    'webReopenSite',
    'webClose',
    'webMissingUrl',
  ]) {
    assert.equal(typeof zhBrowser[key], 'string');
    assert.equal(typeof enBrowser[key], 'string');
  }
  for (const keys of [
    ['actions', 'browserLogin'],
    ['actions', 'webManualCheckin'],
    ['actions', 'checkStatus'],
    ['actions', 'clearBrowser'],
    ['config', 'browserLogin'],
    ['config', 'browserLoginHint'],
    ['toast', 'checkStatusSuccess'],
    ['toast', 'checkStatusFailed'],
    ['toast', 'checkStatusError'],
    ['toast', 'browserOpenFailed'],
    ['toast', 'browserSyncSuccess'],
    ['toast', 'browserSyncFailed'],
  ]) {
    const zhValue = keys.reduce((acc, key) => acc?.[key], zh.plugins.tasks);
    const enValue = keys.reduce((acc, key) => acc?.[key], en.plugins.tasks);
    assert.equal(typeof zhValue, 'string', `zh-CN missing ${keys.join('.')}`);
    assert.equal(typeof enValue, 'string', `en-US missing ${keys.join('.')}`);
  }
});

test('task proxy and secret reveal i18n keys exist in both locales', () => {
  const zh = JSON.parse(readSource('../../../../../i18n/locales/zh-CN.json'));
  const en = JSON.parse(readSource('../../../../../i18n/locales/en-US.json'));
  for (const keys of [
    ['plugins', 'tasks', 'config', 'proxy'],
    ['plugins', 'tasks', 'config', 'proxyHint'],
    ['plugins', 'tasks', 'config', 'proxyProfileRequired'],
    ['plugins', 'tasks', 'config', 'saveProxyBeforeAction'],
    ['plugins', 'tasks', 'config', 'revealSecretFailed'],
    ['plugins', 'tasks', 'config', 'revealSecretMissing'],
    ['plugins', 'tasks', 'form', 'showSecret'],
    ['plugins', 'tasks', 'form', 'hideSecret'],
    ['plugins', 'tasks', 'form', 'revealingSecret'],
    ['plugins', 'tasks', 'table', 'proxyProfile'],
    ['plugins', 'tasks', 'table', 'proxyMissing'],
  ]) {
    const zhValue = keys.reduce((acc, key) => acc?.[key], zh);
    const enValue = keys.reduce((acc, key) => acc?.[key], en);
    assert.equal(typeof zhValue, 'string', `zh-CN missing ${keys.join('.')}`);
    assert.equal(typeof enValue, 'string', `en-US missing ${keys.join('.')}`);
  }
});
