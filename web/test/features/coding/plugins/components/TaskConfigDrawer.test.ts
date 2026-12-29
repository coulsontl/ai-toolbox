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
    /if \(activeTarget\?\.kind === 'new-manifest'\) \{\s*const \{ manifestTask, plugin \} = activeTarget;\s*return \{\s*fields: manifestTask\.fields \?\? \[\],\s*actions: manifestTask\.actions \?\? \[\],\s*statusFields: manifestTask\.statusFields \?\? \[\],\s*browserCapture: manifestTask\.browserCapture \?\? null,\s*script: null,\s*plugin,\s*manifestTask,\s*\};/,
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
  assert.match(drawerSource, /setProxySelection\(normalizeTaskProxySelection\(task\?\.proxySelection\)\);/);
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
    /\} else if \(target\.kind === 'new-manifest'\) \{\s*saved = await savePluginTask\(\{\s*source: 'manifest',\s*runner: target\.manifestTask\.runner,\s*pluginId: target\.plugin\.id,\s*pluginTaskId: target\.manifestTask\.id,\s*entry: target\.manifestTask\.entry \|\| null,\s*tabId: target\.manifestTask\.tabId \?\? null,\s*domains: target\.manifestTask\.domains\?\.length\s*\?\s*target\.manifestTask\.domains\s*:\s*\(target\.plugin\.netAllowHosts \?\? \[\]\),\s*name: trimmedName,\s*description: description\.trim\(\),\s*schedule,\s*jitterMinutes,\s*timeoutSecs,\s*\.\.\.proxySelectionPayload,\s*enabled: true,\s*notifyAllowed,\s*notifyOnFailure,\s*maxRetries: normalizedMaxRetries,\s*retryDelayMinutes: normalizedRetryDelay,\s*values,\s*secrets,\s*clearSecrets: clearedKeys,\s*\}\);/,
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

test('task proxy selection mounts ChannelProxySelect only for non-event runners with helper text', () => {
  assert.match(drawerSource, /import ChannelProxySelect from '\.\/ChannelProxySelect';/);
  assert.match(
    drawerSource,
    /import \{ useProxyProfiles \} from '@\/features\/settings\/hooks\/useProxyProfiles';/,
  );
  assert.match(
    drawerSource,
    /const \{\s*profiles: proxyProfiles,\s*loading: proxyProfilesLoading,\s*loadFailed: proxyProfilesLoadFailed,\s*\} = useProxyProfiles\(open\);/,
  );
  assert.match(
    drawerSource,
    /const \[proxySelection, setProxySelection\] = React\.useState<ProxySelection>\(\{ mode: 'inherit' \}\);/,
  );
  assert.match(
    drawerSource,
    /const currentRunner = editingTask\?\.runner\s*\?\? newManifest\?\.manifestTask\.runner\s*\?\? 'sandbox';/,
  );
  assert.match(
    drawerSource,
    /\{currentRunner !== 'event' \? \(\s*<div className=\{styles\.formRow\}>\s*<span className=\{styles\.formLabel\}>\{t\('plugins\.tasks\.config\.proxy'\)\}<\/span>\s*<div className=\{styles\.formControlStack\}>\s*<ChannelProxySelect\s+context="task"\s+value=\{proxySelection\}\s+onChange=\{setProxySelection\}\s+disabled=\{saving\}\s+profiles=\{proxyProfiles\}\s+profilesLoading=\{proxyProfilesLoading\}\s+profilesLoadFailed=\{proxyProfilesLoadFailed\}\s*\/>\s*<span className=\{styles\.formHelper\}>\{t\('plugins\.tasks\.config\.proxyHint'\)\}<\/span>\s*<\/div>\s*<\/div>\s*\) : null\}/,
  );
  const sourceRowIndex = drawerSource.indexOf("t('plugins.tasks.config.source')");
  const proxyRowIndex = drawerSource.indexOf("t('plugins.tasks.config.proxy')");
  const timeoutRowIndex = drawerSource.indexOf("t('plugins.tasks.config.timeout')");
  assert.ok(
    sourceRowIndex >= 0 && proxyRowIndex > sourceRowIndex && timeoutRowIndex > proxyRowIndex,
    'proxy row should sit in basic settings between source and timeout',
  );
});

test('task proxy profile is validated before save and sent in all three payloads for non-event runners', () => {
  assert.match(
    drawerSource,
    /const unchangedOnLoadFailure = proxyProfilesLoadFailed\s*&& Boolean\(editingTask\)\s*&& isTaskProxySelectionEqual\(proxySelection, editingTask\?\.proxySelection\);\s*if \(\s*currentRunner !== 'event'\s*&& proxySelection\.mode === 'profile'\s*&& !proxyProfilesLoading\s*&& !unchangedOnLoadFailure\s*&& !isTaskProxySelectionValid\(proxySelection, proxyProfiles\)\s*\) \{\s*setFormError\(t\('plugins\.tasks\.config\.proxyProfileRequired'\)\);\s*return;\s*\}/,
  );
  assert.match(
    drawerSource,
    /const proxySelectionPayload = currentRunner === 'event'\s*\?\s*\{\}\s*:\s*\{ proxySelection: buildTaskProxySelectionPayload\(proxySelection\) \};/,
  );
  assert.equal(
    (drawerSource.match(/\.\.\.proxySelectionPayload,/g) ?? []).length,
    3,
  );
  assert.equal(
    (drawerSource.match(/proxySelection: buildTaskProxySelectionPayload\(proxySelection\)/g) ?? []).length,
    1,
  );
  assert.match(
    drawerSource,
    /if \(target\.kind === 'new'\) \{\s*saved = await savePluginTask\(\{\s*source: 'script',[\s\S]*?timeoutSecs,\s*\.\.\.proxySelectionPayload,/,
  );
  assert.match(
    drawerSource,
    /patchPluginTask\(target\.task\.id, \{[\s\S]*?timeoutSecs,\s*\.\.\.proxySelectionPayload,/,
  );
});

test('proxy load failure and event-runner tasks do not block saving', () => {
  // A loaded edit task whose saved profile cannot be resolved because the pool
  // failed to load stays unchanged and must not trigger proxyProfileRequired.
  assert.match(
    drawerSource,
    /const unchangedOnLoadFailure = proxyProfilesLoadFailed\s*&& Boolean\(editingTask\)\s*&& isTaskProxySelectionEqual\(proxySelection, editingTask\?\.proxySelection\);/,
  );
  assert.match(drawerSource, /!unchangedOnLoadFailure\s*&& !isTaskProxySelectionValid\(proxySelection, proxyProfiles\)/);
  // Event runners skip proxy validation entirely and omit proxySelection from
  // all three save/patch payloads so hidden frontend state is never persisted.
  assert.match(drawerSource, /currentRunner !== 'event'\s*&& proxySelection\.mode === 'profile'/);
  assert.match(
    drawerSource,
    /const proxySelectionPayload = currentRunner === 'event'\s*\?\s*\{\}\s*:\s*\{ proxySelection: buildTaskProxySelectionPayload\(proxySelection\) \};/,
  );
});

test('running a declarative action blocks on unsaved proxy changes before unsaved secrets', () => {
  assert.match(
    drawerSource,
    /if \(!isTaskProxySelectionEqual\(proxySelection, editingTask\.proxySelection\)\) \{\s*message\.info\(t\('plugins\.tasks\.config\.saveProxyBeforeAction'\)\);\s*return;\s*\}/,
  );
  assert.match(
    drawerSource,
    /const hasUnsavedSecrets = clearSecrets\.length > 0\s*\|\| editedSecretKeys\.some\(\(key\) => \(secretValues\[key\] \?\? ''\)\.trim\(\) !== ''\);/,
  );
  const proxyGuardIndex = drawerSource.indexOf("t('plugins.tasks.config.saveProxyBeforeAction')");
  const secretsGuardIndex = drawerSource.indexOf("t('plugins.tasks.config.saveSecretsBeforeAction')");
  assert.ok(proxyGuardIndex >= 0 && secretsGuardIndex > proxyGuardIndex);
});

test('saved task secrets are revealed on demand with race-guarded plaintext state', () => {
  assert.match(drawerSource, /revealPluginTaskSecret,/);
  assert.match(drawerSource, /const revealSeqRef = React\.useRef\(0\);/);
  assert.match(
    drawerSource,
    /const \[revealedSecrets, setRevealedSecrets\] = React\.useState<Record<string, string>>\(\{\}\);/,
  );
  assert.match(
    drawerSource,
    /const \[revealingSecretKeys, setRevealingSecretKeys\] = React\.useState<Record<string, boolean>>\(\{\}\);/,
  );
  assert.match(drawerSource, /const \[editedSecretKeys, setEditedSecretKeys\] = React\.useState<string\[\]>\(\[\]\);/);
  assert.match(
    drawerSource,
    /const handleRevealSecret = async \(key: string\): Promise<string \| null> => \{\s*if \(!editingTask\) return null;\s*const cached = revealedSecrets\[key\];\s*if \(cached !== undefined\) return cached;\s*if \(revealingSecretKeys\[key\]\) return null;\s*const sequence = revealSeqRef\.current;/,
  );
  assert.match(drawerSource, /const value = await revealPluginTaskSecret\(editingTask\.id, key\);/);
  assert.match(drawerSource, /if \(sequence !== revealSeqRef\.current\) return null;/);
  assert.match(
    drawerSource,
    /t\('plugins\.tasks\.config\.revealSecretFailed', \{ error: formatPluginError\(error\) \}\)/,
  );
  assert.match(drawerSource, /t\('plugins\.tasks\.config\.revealSecretMissing'\)/);
  assert.equal((drawerSource.match(/setRevealedSecrets\(\{\}\);/g) ?? []).length, 2);
  assert.equal((drawerSource.match(/setRevealingSecretKeys\(\{\}\);/g) ?? []).length, 2);
  assert.equal((drawerSource.match(/setEditedSecretKeys\(\[\]\);/g) ?? []).length, 2);
  assert.equal((drawerSource.match(/revealSeqRef\.current \+= 1;/g) ?? []).length, 2);
});

test('only edited secrets are submitted and viewing a revealed secret is not an unsaved change', () => {
  assert.match(
    drawerSource,
    /const revealedValue = revealedSecrets\[key\];\s*const matchesRevealed = !clearSecrets\.includes\(key\)\s*&& revealedValue !== undefined\s*&& value === revealedValue;/,
  );
  assert.match(
    drawerSource,
    /if \(matchesRevealed\) \{\s*\/\/[^\n]*\n(?:\s*\/\/[^\n]*\n)*\s*setSecretValues\(\(current\) => \{\s*const next = \{ \.\.\.current \};\s*delete next\[key\];\s*return next;\s*\}\);\s*setEditedSecretKeys\(\(current\) => current\.filter\(\(item\) => item !== key\)\);\s*return;\s*\}/,
  );
  assert.match(
    drawerSource,
    /if \(clear\) \{\s*setSecretValues\(\(current\) => \{\s*const next = \{ \.\.\.current \};\s*delete next\[key\];\s*return next;\s*\}\);\s*setEditedSecretKeys\(\(current\) => current\.filter\(\(item\) => item !== key\)\);\s*\}/,
  );
  assert.match(
    drawerSource,
    /const secrets = Object\.fromEntries\(\s*editedSecretKeys\s*\.map\(\(key\) => \[key, secretValues\[key\] \?\? ''\] as const\)\s*\.filter\(\(\[, value\]\) => isSubmitableTaskSecretValue\(value\)\),\s*\);/,
  );
  assert.match(
    drawerSource,
    /const clearedKeys = clearSecrets\.filter\(\(key\) => !secrets\[key\]\);/,
  );
  assert.match(
    drawerSource,
    /<TaskDeclarativeForm[\s\S]*?revealedSecrets=\{revealedSecrets\}\s*revealingSecretKeys=\{revealingSecretKeys\}\s*onRevealSecret=\{handleRevealSecret\}\s*resetKey=\{`\$\{targetKey\}:\$\{open \? 'open' : 'closed'\}`\}/,
  );
});

test('emptying a saved secret moves it to clearSecrets and drops draft and edit marks', () => {
  assert.match(
    drawerSource,
    /const savedSecret = Boolean\(editingTask\?\.savedSecrets\?\.\[key\]\);\s*if \(savedSecret && value === ''\) \{\s*\/\/[^\n]*\n(?:\s*\/\/[^\n]*\n)*\s*setClearSecrets\(\(current\) => \(\s*current\.includes\(key\) \? current : \[\.\.\.current, key\]\s*\)\);\s*setSecretValues\(\(current\) => \{\s*const next = \{ \.\.\.current \};\s*delete next\[key\];\s*return next;\s*\}\);\s*setEditedSecretKeys\(\(current\) => current\.filter\(\(item\) => item !== key\)\);\s*return;\s*\}/,
  );
  // Typing a non-empty value lifts the pending clear and resumes normal editing.
  assert.match(
    drawerSource,
    /if \(value\.trim\(\) && clearSecrets\.includes\(key\)\) \{\s*setClearSecrets\(\(current\) => current\.filter\(\(item\) => item !== key\)\);\s*\}/,
  );
  assert.match(
    drawerSource,
    /setSecretValues\(\(current\) => \(\{ \.\.\.current, \[key\]: value \}\)\);\s*setEditedSecretKeys\(\(current\) => \(\s*current\.includes\(key\) \? current : \[\.\.\.current, key\]\s*\)\);/,
  );
  // The matchesRevealed branch is skipped while cleared so retyping after a
  // clear never snaps back to the mask or keeps a stale clear marker.
  assert.match(
    drawerSource,
    /const matchesRevealed = !clearSecrets\.includes\(key\)\s*&& revealedValue !== undefined\s*&& value === revealedValue;/,
  );
});

test('reverting an edited secret to the revealed plaintext clears its draft so hiding restores the fixed mask', () => {
  const matchesRevealedStart = drawerSource.indexOf('const matchesRevealed');
  const normalEditStart = drawerSource.indexOf('setSecretValues((current) => ({ ...current, [key]: value }));', matchesRevealedStart);
  assert.ok(matchesRevealedStart >= 0 && normalEditStart > matchesRevealedStart);
  const matchesRevealedBranch = drawerSource.slice(matchesRevealedStart, normalEditStart);
  assert.match(
    matchesRevealedBranch,
    /if \(matchesRevealed\) \{[\s\S]*?setSecretValues\(\(current\) => \{\s*const next = \{ \.\.\.current \};\s*delete next\[key\];\s*return next;\s*\}\);\s*setEditedSecretKeys\(\(current\) => current\.filter\(\(item\) => item !== key\)\);\s*return;\s*\}/,
  );
});

test('config drawer mounts the cookie-only browser login flow for supported saved tasks', () => {
  assert.match(
    drawerSource,
    /import \{ isWebRuntime \} from '@\/platform\/runtimeCapabilities';/,
  );
  assert.match(
    drawerSource,
    /openPluginTaskBrowser\(\s*editingTask\.id,\s*draftBaseUrl,\s*null,\s*values,\s*'cookie_only',\s*\)/,
  );
  assert.match(
    drawerSource,
    /const showBrowserLogin = desktopRuntime\s*&& Boolean\(editingTask\)\s*&& Boolean\(browserCapture\)\s*&& \(!hasAuthTypeField \|\| String\(values\.authType \?\? ''\) === 'cookie'\);/,
  );
  assert.match(
    drawerSource,
    /<TaskBrowserSessionModal\s+open=\{browserModalOpen\}\s+taskId=\{editingTask\?\.id \?\? null\}[\s\S]*?captureMode="cookie_only"\s+draftValues=\{values\}/,
  );
  assert.match(drawerSource, /t\('plugins\.tasks\.config\.browserLogin'\)/);
  assert.match(drawerSource, /t\('plugins\.tasks\.config\.browserLoginHint'\)/);
  assert.match(
    drawerSource,
    /const handleBrowserCaptured = \(result: PluginTaskRunResult\) => \{\s*applyBrowserSyncedTask\(\s*result\.task,\s*result\.outcome\.patchForm \?\? null,\s*result\.outcome,\s*\);\s*\};/,
  );
  assert.match(
    drawerSource,
    /setClearSecrets\(\(current\) => current\.filter\(\(key\) => key !== 'cookie'\)\);/,
  );
  assert.match(
    drawerSource,
    /setEditedSecretKeys\(\(current\) => current\.filter\(\(key\) => key !== 'cookie'\)\);/,
  );
  assert.match(
    drawerSource,
    /clearBrowserCookieDraft\(\);\s*onSaved\(task\);/,
  );
});
