import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const notifySource = readFileSync(
  new URL(
    '../../../../../features/coding/plugins/components/TaskNotifyModal.tsx',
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

test('wecom and dingtalk channel drafts default to markdown and round-trip the saved format', () => {
  assert.match(notifySource, /messageFormat: PluginTaskNotifyMessageFormat;/);
  assert.match(notifySource, /messageFormat: channel\.messageFormat \?\? 'markdown',/);
  assert.match(notifySource, /messageFormat: 'markdown',/);
  assert.match(
    notifySource,
    /if \(channel\.kind === 'wecom' \|\| channel\.kind === 'dingtalk'\) \{\s*patch\.messageFormat = channel\.messageFormat;\s*patch\.stripMarkdown = channel\.stripMarkdown;\s*\}/,
  );
});

test('stripMarkdown defaults to true and is sent for wecom and dingtalk channels', () => {
  assert.match(notifySource, /stripMarkdown: boolean;/);
  assert.match(notifySource, /stripMarkdown: channel\.stripMarkdown \?\? true,/);
  assert.match(notifySource, /messageFormat: 'markdown',\s*stripMarkdown: true,/);
  assert.match(
    notifySource,
    /if \(channel\.kind === 'wecom' \|\| channel\.kind === 'dingtalk'\) \{\s*patch\.messageFormat = channel\.messageFormat;\s*patch\.stripMarkdown = channel\.stripMarkdown;\s*\}/,
  );
});

test('stripMarkdown switch is shown only for plain-text format and updates the draft', () => {
  assert.match(
    notifySource,
    /\{channel\.messageFormat === 'text' \? renderFieldRow\(\s*t\('plugins\.tasks\.notify\.stripMarkdown'\),\s*<>[\s\S]*?<Switch\s+checked=\{channel\.stripMarkdown\}\s+disabled=\{saving\}\s+onChange=\{\(checked\) => updateChannel\(channel\.id, \{ stripMarkdown: checked \}\)\}\s*\/>[\s\S]*?t\('plugins\.tasks\.notify\.stripMarkdownHint'\)/,
  );
});

test('wecom and dingtalk render a message format segmented control with the wecom hint', () => {
  assert.match(notifySource, /import \{ SegmentedTabs \} from '@\/components\/common\/SegmentedTabs';/);
  assert.match(notifySource, /<SegmentedTabs<PluginTaskNotifyMessageFormat>/);
  assert.match(notifySource, /value: 'markdown', label: t\('plugins\.tasks\.notify\.messageFormatMarkdown'\)/);
  assert.match(notifySource, /value: 'text', label: t\('plugins\.tasks\.notify\.messageFormatText'\)/);
  assert.match(notifySource, /t\('plugins\.tasks\.notify\.messageFormat'\)/);
  assert.match(
    notifySource,
    /case 'wecom':\s*return \(\s*<>[\s\S]*?renderMessageFormatRow\(\s*channel,\s*t\('plugins\.tasks\.notify\.wecomMessageFormatHint'\),\s*\)/,
  );
  assert.match(
    notifySource,
    /case 'dingtalk':\s*return \(\s*<>[\s\S]*?renderMessageFormatRow\(\s*channel,\s*t\('plugins\.tasks\.notify\.dingtalkMessageFormatHint'\),\s*\)/,
  );
});

test('notify modal never uses antd Alert and imports UI through the shared gateway', () => {
  assert.equal(/<Alert\b/.test(notifySource), false);
  assert.equal(/from ['"]antd['"]/.test(notifySource), false);
  assert.equal(/from ['"]@\/ui['"]/.test(notifySource), true);
});

test('channel field label column fits the strip-markdown label on one line', () => {
  assert.match(
    overlaysStyles,
    /\.channelFieldRow\s*\{[\s\S]*?grid-template-columns:\s*108px minmax\(0, 1fr\);/,
  );
});
