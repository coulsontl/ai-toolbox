import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const editorSource = readFileSync(
  new URL(
    '../../../../../features/coding/plugins/components/TaskScriptEditorModal.tsx',
    import.meta.url,
  ),
  'utf8',
);

const editorStyles = readFileSync(
  new URL(
    '../../../../../features/coding/plugins/components/TaskScriptEditorModal.module.less',
    import.meta.url,
  ),
  'utf8',
);

test('preview passes the selected task instance id so the backend can decrypt saved secrets', () => {
  assert.match(
    editorSource,
    /previewTaskScript\(\s*target,\s*actionId,\s*valuesForRun,\s*previewStorage,\s*selectedSourceTask\?\.id \?\? null,\s*\)/,
  );
});

test('preview reuses task params and saved secrets read-only while a source task is selected', () => {
  assert.match(editorSource, /nonSecretTaskValues\(draft\.fields \?\? \[\], task\.values\)/);
  assert.match(editorSource, /savedSecrets=\{previewSavedSecrets\}/);
  assert.match(editorSource, /savedSecretsLocked=\{Boolean\(selectedSourceTask\)\}/);
  assert.match(
    editorSource,
    /label: `\$\{task\.name\} · \$\{taskStatusLabel\(task\.lastStatus, t\)\}`/,
  );
  assert.match(editorSource, /onOpenTaskConfig\(selectedSourceTask\)/);
  assert.match(editorSource, /t\('plugins\.tasks\.editor\.preview\.sourceTaskNone'\)/);
  assert.match(
    editorSource,
    /<InlineNotice\s+type="info"\s+title=\{!selectedSourceTask && previewHasSecretFields\s*\?\s*t\('plugins\.tasks\.editor\.preview\.secretNotStoredNotice'\)\s*:\s*t\('plugins\.tasks\.editor\.preview\.scriptBoundaryNotice'\)\}\s*\/>/,
  );
  // The preview pane shows a single top info notice instead of stacking two.
  assert.equal((editorSource.match(/<InlineNotice\s+type="info"/g) ?? []).length, 1);
});

test('preview HTTP side-effect notice uses warning styling', () => {
  assert.match(
    editorSource,
    /<InlineNotice type="warning" title=\{t\('plugins\.tasks\.editor\.preview\.previewNotice'\)\} \/>/,
  );
});

test('preview HTTP side-effect notice documents the real sandbox trigger path', () => {
  for (const locale of ['zh-CN', 'en-US']) {
    const messages = JSON.parse(
      readFileSync(
        new URL(`../../../../../i18n/locales/${locale}.json`, import.meta.url),
        'utf8',
      ),
    );
    const previewNotice: string = messages.plugins.tasks.editor.preview.previewNotice;
    assert.match(previewNotice, /ctx\.task\.trigger === "preview"/);
    assert.doesNotMatch(previewNotice, /ctx\.trigger/);
  }
});

test('field card keeps placeholder single-line and turns description into an auto-sizing textarea', () => {
  assert.equal((editorSource.match(/styles\.flexInput/g) ?? []).length, 0);
  assert.doesNotMatch(editorStyles, /\.flexInput\s*\{/);
  assert.match(
    editorSource,
    /<Input\.TextArea\s+value=\{field\.description \?\? ''\}\s+autoSize=\{\{ minRows: 2, maxRows: 4 \}\}/,
  );
  assert.match(editorSource, /t\('plugins\.tasks\.editor\.fields\.placeholderLabel'\)/);
  assert.match(editorSource, /t\('plugins\.tasks\.editor\.fields\.descriptionLabel'\)/);
  assert.match(editorSource, /t\('plugins\.tasks\.editor\.fields\.keyLabel'\)/);
  assert.match(editorSource, /t\('plugins\.tasks\.editor\.fields\.labelLabel'\)/);
  assert.match(editorSource, /t\('plugins\.tasks\.editor\.fields\.typeLabel'\)/);
  assert.match(editorStyles, /\.miniField\s*\{[\s\S]*?flex-direction: column;/);
  assert.match(editorStyles, /\.miniLabel\s*\{[\s\S]*?font-size: 11px;/);
});

test('action card keeps id, label and row buttons on the first row and stacks options and confirm below', () => {
  const actionStart = editorSource.indexOf('const renderActionCard');
  const actionEnd = editorSource.indexOf('const renderStatusFieldCard', actionStart);
  assert.ok(actionStart >= 0 && actionEnd > actionStart);
  const actionSource = editorSource.slice(actionStart, actionEnd);

  assert.equal((actionSource.match(/className=\{styles\.itemRow\}/g) ?? []).length, 2);
  const firstRowStart = actionSource.indexOf('<div className={styles.itemRow}>');
  const secondRowStart = actionSource.indexOf('<div className={styles.itemRow}>', firstRowStart + 1);
  const confirmValueIndex = actionSource.indexOf("value={action.confirm ?? ''}");
  const confirmTagStart = actionSource.lastIndexOf('<Input', confirmValueIndex);
  assert.ok(firstRowStart >= 0 && secondRowStart > firstRowStart);
  assert.ok(confirmValueIndex > secondRowStart && confirmTagStart > secondRowStart);

  const firstRow = actionSource.slice(firstRowStart, secondRowStart);
  assert.match(firstRow, /className=\{styles\.fieldKeyInput\}/);
  assert.match(firstRow, /className=\{styles\.fieldLabelInput\}/);
  assert.match(firstRow, /className=\{styles\.itemButtons\}/);
  assert.doesNotMatch(
    firstRow,
    /styles\.(?:typeSelect|placementSelect|fieldSelect|cooldownInput|flexInput)/,
  );
  assert.doesNotMatch(firstRow, /action\.confirm/);

  const secondRow = actionSource.slice(secondRowStart, confirmTagStart);
  assert.match(secondRow, /className=\{styles\.typeSelect\}/);
  assert.match(secondRow, /className=\{styles\.placementSelect\}/);
  assert.match(secondRow, /action\.placement === 'inline' \? \(/);
  assert.match(secondRow, /className=\{styles\.fieldSelect\}/);
  assert.match(secondRow, /className=\{styles\.cooldownInput\}/);
  assert.doesNotMatch(secondRow, /styles\.(?:fieldKeyInput|fieldLabelInput|itemButtons|flexInput)/);
  assert.doesNotMatch(secondRow, /action\.confirm/);

  const confirmTagEnd = actionSource.indexOf('/>', confirmValueIndex);
  const confirmTag = actionSource.slice(confirmTagStart, confirmTagEnd + 2);
  assert.match(confirmTag, /^<Input\s+value=\{action\.confirm \?\? ''\}/);
  assert.doesNotMatch(confirmTag, /className=/);
  assert.doesNotMatch(confirmTag, /styles\.flexInput/);

  assert.match(editorStyles, /\.itemButtons\s*\{[\s\S]*?flex: 0 0 auto;/);
});

test('default schedule supports an optional IANA timezone on cron mode', () => {
  assert.match(editorSource, /const updateCronSchedule = \(patch: \{ expr\?: string; timezone\?: string \| null \}\)/);
  assert.match(editorSource, /updateCronSchedule\(\{ expr: event\.target\.value \}\)/);
  assert.match(editorSource, /updateCronSchedule\(\{ expr: preset\.expr \}\)/);
  assert.match(editorSource, /options=\{taskTimezoneOptions\(schedule\.timezone\)/);
  assert.match(editorSource, /t\('plugins\.tasks\.editor\.basic\.timezone'\)/);
  assert.match(editorSource, /const normalizedSchedule: PluginTaskSchedule = schedule\.kind === 'cron'/);
});
