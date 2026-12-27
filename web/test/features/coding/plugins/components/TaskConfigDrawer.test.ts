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

test('drawer form rows align labels with readonly values and switch controls', () => {
  assert.match(overlaysStyles, /\.formRow\s*\{[\s\S]*?align-items: start;/);
  assert.match(overlaysStyles, /\.formLabel\s*\{[\s\S]*?padding-top: 6px;/);
  assert.match(overlaysStyles, /\.readonlyValue\s*\{[\s\S]*?padding-top: 6px;/);
  assert.match(
    overlaysStyles,
    /\.inlineSwitchRow\s*\{[\s\S]*?min-height: 28px;[\s\S]*?align-items: center;/,
  );
  assert.match(overlaysStyles, /\.timezoneSelect\s*\{[\s\S]*?width: 240px;/);
});

test('jitter offset is initialized, clamped to 0-60 and sent on create and patch', () => {
  assert.match(drawerSource, /const \[jitterMinutes, setJitterMinutes\] = React\.useState\(0\);/);
  assert.match(
    drawerSource,
    /setJitterMinutes\(Math\.min\(60, Math\.max\(0, Math\.round\(task\?\.jitterMinutes \?\? 0\)\)\)\);/,
  );
  assert.match(
    drawerSource,
    /savePluginTask\(\{[\s\S]*?schedule,\s*jitterMinutes,/,
  );
  assert.match(
    drawerSource,
    /patchPluginTask\(target\.task\.id, \{[\s\S]*?schedule,\s*jitterMinutes,/,
  );
  assert.match(
    drawerSource,
    /min=\{0\}\s*max=\{60\}\s*precision=\{0\}\s*value=\{jitterMinutes\}\s*suffix=\{t\('plugins\.tasks\.config\.minutesUnit'\)\}\s*onChange=\{\(next\) => setJitterMinutes\(Math\.min\(60, Math\.max\(0, Math\.round\(next \?\? 0\)\)\)\)\}/,
  );
  assert.match(drawerSource, /t\('plugins\.tasks\.config\.jitter'\)/);
  assert.match(drawerSource, /t\('plugins\.tasks\.config\.jitterHint'\)/);
  assert.match(
    drawerSource,
    /\{jitterMinutes > 0 \? \(\s*<span className=\{styles\.formHelper\}>\s*\{t\('plugins\.tasks\.config\.jitterPreviewHint', \{ minutes: jitterMinutes \}\)\}\s*<\/span>\s*\) : null\}/,
  );
});

test('jitter row sits after schedule fields and before the next-run preview for every mode', () => {
  const timezoneRow = drawerSource.indexOf("t('plugins.tasks.config.timezone')");
  const jitterRow = drawerSource.indexOf("t('plugins.tasks.config.jitter')");
  const schedulePreview = drawerSource.indexOf('className={styles.schedulePreview}');
  const jitterRowStart = drawerSource.lastIndexOf('<div className={styles.formRow}>', jitterRow);
  const jitterRowEnd = drawerSource.indexOf('</div>\n          </div>', jitterRow);
  assert.ok(timezoneRow >= 0 && jitterRow > timezoneRow);
  assert.ok(schedulePreview > jitterRow);
  assert.ok(jitterRowStart > 0 && jitterRowEnd > jitterRow);
  assert.doesNotMatch(drawerSource.slice(jitterRowStart, jitterRowEnd), /scheduleMode/);
});

test('config drawer uses 720px width and narrow viewports stay within the screen', () => {
  assert.match(drawerSource, /<Drawer\s+open=\{open\}\s+size=\{720\}/);
  assert.doesNotMatch(drawerSource, /size=\{680\}/);
  assert.match(
    overlaysStyles,
    /\.drawerRoot\s*\{\s*@media \(max-width: 760px\) \{\s*:global\(\.ant-drawer-content-wrapper\) \{\s*max-width: 100vw;/,
  );
  assert.doesNotMatch(overlaysStyles, /@media \(max-width: 720px\)/);
});

test('task config target supports creating from a plugin manifest task', () => {
  assert.match(
    drawerSource,
    /\|\s*\{ kind: 'new-manifest'; plugin: InstalledPluginRecord; manifestTask: PluginTaskManifest \};/,
  );
  assert.match(
    drawerSource,
    /activeTarget\.kind === 'new-manifest'\s*\?\s*`new-manifest:\$\{activeTarget\.plugin\.id\}:\$\{activeTarget\.manifestTask\.id\}`/,
  );
});

test('new-manifest resolution uses the manifest task fields and plugin', () => {
  assert.match(
    drawerSource,
    /if \(activeTarget\?\.kind === 'new-manifest'\) \{\s*const \{ manifestTask, plugin \} = activeTarget;\s*return \{\s*fields: manifestTask\.fields \?\? \[\],\s*actions: manifestTask\.actions \?\? \[\],\s*statusFields: manifestTask\.statusFields \?\? \[\],\s*script: null,\s*plugin,\s*manifestTask,\s*\};/,
  );
});

test('new-manifest initialization seeds defaults from the manifest task and plugin permissions', () => {
  assert.match(
    drawerSource,
    /const schedule: PluginTaskSchedule = task\?\.schedule\s*\?\? script\?\.defaultSchedule\s*\?\? manifestTask\?\.defaultSchedule\s*\?\? \{ kind: 'cron', expr: DEFAULT_CRON \};/,
  );
  assert.match(
    drawerSource,
    /resolveManifestTaskTitle\(manifestTask, i18n\.language\)/,
  );
  assert.match(
    drawerSource,
    /setDescription\(task\?\.description \?\? script\?\.description \?\? manifestTask\?\.description \?\? ''\);/,
  );
  assert.match(
    drawerSource,
    /setTimeoutSecs\(\s*task\?\.timeoutSecs \?\? script\?\.defaultTimeoutSecs \?\? \(manifestTask\?\.timeoutSecs \|\| 60\),?\s*\);/,
  );
  assert.match(
    drawerSource,
    /Boolean\(manifestTarget\.plugin\.permissions\?\.includes\('tasks:notify'\)\)/,
  );
  assert.match(
    drawerSource,
    /setValues\(\{\s*\.\.\.defaultValuesForFields\(initialResolution\.fields\),\s*\.\.\.\(task\?\.values \?\? \{\}\),\s*\}\);/,
  );
  assert.match(drawerSource, /setNotifyOnFailure\(task\?\.notifyOnFailure \?\? true\);/);
  assert.match(drawerSource, /setMaxRetries\(Math\.min\(5, Math\.max\(0, Math\.round\(task\?\.maxRetries \?\? 0\)\)\)\);/);
  assert.match(drawerSource, /setRetryDelayMinutes\(Math\.min\(180, Math\.max\(1, Math\.round\(task\?\.retryDelayMinutes \?\? 10\)\)\)\);/);
  assert.match(drawerSource, /setJitterMinutes\(Math\.min\(60, Math\.max\(0, Math\.round\(task\?\.jitterMinutes \?\? 0\)\)\)\);/);
  assert.match(drawerSource, /setSecretValues\(\{\}\);/);
  assert.match(drawerSource, /setClearSecrets\(\[\]\);/);
});

test('new-manifest source label combines manifest source, runner and plugin name', () => {
  assert.match(
    drawerSource,
    /if \(newManifest\) \{\s*return \[\s*taskSourceLabel\('manifest', t\),\s*taskRunnerLabel\(newManifest\.manifestTask\.runner, t\),\s*newManifest\.plugin\.displayName \|\| newManifest\.plugin\.packageName,\s*\]\.join\(' · '\);\s*\}/,
  );
});

test('new-manifest save posts manifest source, runner, plugin ids and fallback domains', () => {
  assert.match(
    drawerSource,
    /\} else if \(target\.kind === 'new-manifest'\) \{\s*saved = await savePluginTask\(\{\s*source: 'manifest',\s*runner: target\.manifestTask\.runner,\s*pluginId: target\.plugin\.id,\s*pluginTaskId: target\.manifestTask\.id,\s*entry: target\.manifestTask\.entry \|\| null,\s*tabId: target\.manifestTask\.tabId \?\? null,\s*domains: target\.manifestTask\.domains\?\.length\s*\?\s*target\.manifestTask\.domains\s*:\s*\(target\.plugin\.netAllowHosts \?\? \[\]\),\s*name: trimmedName,\s*description: description\.trim\(\),\s*schedule,\s*jitterMinutes,\s*timeoutSecs,\s*enabled: true,\s*notifyAllowed,\s*notifyOnFailure,\s*maxRetries: normalizedMaxRetries,\s*retryDelayMinutes: normalizedRetryDelay,\s*values,\s*secrets,\s*clearSecrets: clearedKeys,\s*\}\);/,
  );
});

test('script new-task save keeps script source and sandbox runner', () => {
  assert.match(
    drawerSource,
    /if \(target\.kind === 'new'\) \{\s*saved = await savePluginTask\(\{\s*source: 'script',\s*runner: 'sandbox',\s*scriptId: target\.script\.id,\s*domains: target\.script\.domains \?\? \[\],/,
  );
});

test('new-manifest uses the create title', () => {
  assert.match(
    drawerSource,
    /title=\{activeTarget\?\.kind === 'new' \|\| activeTarget\?\.kind === 'new-manifest'\s*\?\s*t\('plugins\.tasks\.config\.createTitle'\)\s*:\s*t\('plugins\.tasks\.config\.editTitle'\)\}/,
  );
});
