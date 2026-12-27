import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const drawerSource = readFileSync(
  new URL(
    '../../../../../features/coding/plugins/components/TaskConfigDrawer.tsx',
    import.meta.url,
  ),
  'utf8',
);

const overlaysStyles = readFileSync(
  new URL(
    '../../../../../features/coding/plugins/components/TaskOverlays.module.less',
    import.meta.url,
  ),
  'utf8',
);

test('cron preview forwards the selected IANA timezone', () => {
  assert.match(drawerSource, /const previewTimezone = timezone\.trim\(\) \|\| null;/);
  assert.match(drawerSource, /previewPluginTaskCron\(effectiveCron, 3, previewTimezone\)/);
  assert.match(drawerSource, /\}, \[effectiveCron, open, scheduleMode, timezone\]\);/);
  assert.match(drawerSource, /formatTaskTimestamp\(timestamp, i18n\.language, timezone\.trim\(\) \|\| null\)/);
});

test('schedule saves timezone only when non-empty and reads it on edit', () => {
  assert.match(drawerSource, /setTimezone\(schedule\.kind === 'cron' \? \(schedule\.timezone \?\? ''\)\.trim\(\) : ''\);/);
  assert.match(
    drawerSource,
    /trimmedTimezone\s*\?\s*\{ kind: 'cron', expr: effectiveCron, timezone: trimmedTimezone \}\s*:\s*\{ kind: 'cron', expr: effectiveCron \}/,
  );
  assert.match(drawerSource, /options=\{taskTimezoneOptions\(timezone\)/);
  assert.match(drawerSource, /allowClear/);
  assert.match(drawerSource, /t\('plugins\.tasks\.config\.timezone'\)/);
});

test('failure alert and retry settings are initialized and sent on save and patch', () => {
  assert.match(drawerSource, /setNotifyOnFailure\(task\?\.notifyOnFailure \?\? true\);/);
  assert.match(drawerSource, /setMaxRetries\(Math\.min\(5, Math\.max\(0, Math\.round\(task\?\.maxRetries \?\? 0\)\)\)\);/);
  assert.match(drawerSource, /setRetryDelayMinutes\(Math\.min\(180, Math\.max\(1, Math\.round\(task\?\.retryDelayMinutes \?\? 10\)\)\)\);/);
  assert.match(
    drawerSource,
    /savePluginTask\(\{[\s\S]*?notifyOnFailure,[\s\S]*?maxRetries: normalizedMaxRetries,[\s\S]*?retryDelayMinutes: normalizedRetryDelay,/,
  );
  assert.match(
    drawerSource,
    /patchPluginTask\(target\.task\.id, \{[\s\S]*?notifyOnFailure,[\s\S]*?maxRetries: normalizedMaxRetries,[\s\S]*?retryDelayMinutes: normalizedRetryDelay,/,
  );
  assert.match(drawerSource, /disabled=\{!notifyAllowed\}/);
  assert.match(drawerSource, /t\('plugins\.tasks\.config\.notifyOnFailureNeedsNotify'\)/);
  assert.match(drawerSource, /t\('plugins\.tasks\.config\.retryDelayHint'\)/);
  assert.match(drawerSource, /\{maxRetries > 0 \? \(/);
  assert.match(drawerSource, /min=\{0\}[\s\S]*?max=\{5\}[\s\S]*?value=\{maxRetries\}/);
  assert.match(drawerSource, /min=\{1\}[\s\S]*?max=\{180\}[\s\S]*?value=\{retryDelayMinutes\}/);
});

test('drawer form rows top-align labels against multi-line controls', () => {
  assert.match(overlaysStyles, /\.formRow\s*\{[\s\S]*?align-items: start;/);
  assert.match(overlaysStyles, /\.formLabel\s*\{[\s\S]*?padding-top: 6px;/);
  assert.match(overlaysStyles, /\.timezoneSelect\s*\{[\s\S]*?width: 240px;/);
});

test('config drawer uses 680px width and narrow viewports stay within the screen', () => {
  assert.match(drawerSource, /<Drawer\s+open=\{open\}\s+size=\{680\}/);
  assert.doesNotMatch(drawerSource, /size=\{580\}/);
  assert.match(
    overlaysStyles,
    /\.drawerRoot\s*\{\s*@media \(max-width: 720px\) \{\s*:global\(\.ant-drawer-content-wrapper\) \{\s*max-width: 100vw;/,
  );
  assert.doesNotMatch(overlaysStyles, /@media \(max-width: 640px\)/);
});
