import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const formSource = readFileSync(
  new URL(
    '../../../../../features/coding/plugins/components/TaskDeclarativeForm.tsx',
    import.meta.url,
  ),
  'utf8',
);

const formStyles = readFileSync(
  new URL(
    '../../../../../features/coding/plugins/components/TaskDeclarativeForm.module.less',
    import.meta.url,
  ),
  'utf8',
);

const ruleBody = (className: string): string => {
  const match = formStyles.match(new RegExp(`\\.${className}\\s*\\{([^}]*)\\}`));
  return match?.[1] ?? '';
};

test('locked saved secrets reuse the task secret without exposing a clear action', () => {
  assert.match(formSource, /savedSecretsLocked\?: boolean;/);
  assert.match(formSource, /if \(savedSecretsLocked\) \{[\s\S]*?t\('plugins\.tasks\.form\.secretPreviewReuseHint'\)/);
  assert.match(
    formSource,
    /savedSecrets\[field\.key\]\) \{\s*return savedSecretsLocked\s*\?\s*t\('plugins\.tasks\.form\.secretReusePlaceholder'\)\s*:\s*t\('plugins\.tasks\.form\.secretSavedPlaceholder'\);/,
  );
  assert.match(formStyles, /\.secretLockedHint\s*\{/);
});

test('declarative form fields stack label, control and description vertically at full width', () => {
  const fieldRow = ruleBody('fieldRow');
  assert.match(fieldRow, /display: flex;/);
  assert.match(fieldRow, /flex-direction: column;/);
  assert.match(fieldRow, /gap: 6px;/);
  assert.doesNotMatch(formStyles, /grid-template-columns/);

  const fieldHeader = ruleBody('fieldHeader');
  assert.match(fieldHeader, /justify-content: space-between;/);
  assert.match(fieldHeader, /align-items: baseline;/);
  assert.match(fieldHeader, /gap: 8px;/);

  const fieldLabel = ruleBody('fieldLabel');
  assert.match(fieldLabel, /color: var\(--pl-text-primary\);/);
  assert.match(fieldLabel, /font-size: 12\.5px;/);
  assert.match(fieldLabel, /font-weight: 500;/);
  assert.match(fieldLabel, /text-align: left;/);
  assert.doesNotMatch(fieldLabel, /padding-top/);

  const fieldDescription = ruleBody('fieldDescription');
  assert.match(fieldDescription, /font-size: 11\.5px;/);
  assert.match(fieldDescription, /line-height: 1\.5;/);
  assert.match(fieldDescription, /color: var\(--pl-text-muted\);/);

  const fieldControl = ruleBody('fieldControl');
  assert.match(fieldControl, /width: 100%;/);

  const nonSwitchStart = formSource.indexOf('const secretAction');
  const nonSwitchEnd = formSource.indexOf('const statusEntries', nonSwitchStart);
  assert.ok(nonSwitchStart >= 0 && nonSwitchEnd > nonSwitchStart);
  const nonSwitchBranch = formSource.slice(nonSwitchStart, nonSwitchEnd);
  assert.match(
    nonSwitchBranch,
    /<div className=\{styles\.fieldHeader\}>\s*\{renderFieldLabel\(field\)\}\s*<\/div>/,
  );
  assert.match(
    nonSwitchBranch,
    /<div className=\{styles\.fieldControl\}>\s*<div className=\{styles\.controlWithAction\}>\s*<div className=\{styles\.controlMain\}>\{renderControl\(field\)\}<\/div>\s*\{hasControlActions \? \(\s*<div className=\{styles\.inlineActions\}>\s*\{secretAction\}\s*\{inlineActions\.map\(renderActionButton\)\}\s*<\/div>\s*\) : null\}\s*<\/div>\s*\{field\.secret \? renderSecretHint\(field\) : null\}\s*<\/div>\s*\{description\}\s*<\/div>/,
  );
  assert.doesNotMatch(
    nonSwitchBranch,
    /\{description\}[\s\S]*?<div className=\{styles\.fieldControl\}>/,
  );
  assert.doesNotMatch(nonSwitchBranch, /styles\.fieldHeaderMeta/);
});

test('switch fields keep the switch on the label header row with description below', () => {
  const switchStart = formSource.indexOf("if (field.type === 'switch')");
  const switchEnd = formSource.indexOf('const secretAction', switchStart);
  assert.ok(switchStart >= 0 && switchEnd > switchStart);
  const switchBranch = formSource.slice(switchStart, switchEnd);
  assert.match(
    switchBranch,
    /<div className=\{`\$\{styles\.fieldHeader\} \$\{styles\.fieldHeaderSwitch\}`\}>/,
  );
  assert.match(
    switchBranch,
    /\{renderFieldLabel\(field\)\}[\s\S]*?<div className=\{styles\.fieldHeaderMeta\}>[\s\S]*?\{renderControl\(field\)\}[\s\S]*?\{description\}/,
  );
  assert.doesNotMatch(switchBranch, /styles\.fieldControl/);
  assert.match(ruleBody('fieldHeaderSwitch'), /align-items: center;/);
});

test('saved secret clear action sits to the right of the control while hints and descriptions stay below', () => {
  const controlWithAction = ruleBody('controlWithAction');
  assert.match(controlWithAction, /display: flex;/);
  assert.match(controlWithAction, /align-items: center;/);
  assert.match(controlWithAction, /gap: 8px;/);
  assert.doesNotMatch(controlWithAction, /flex-wrap: wrap/);

  const controlMain = ruleBody('controlMain');
  assert.match(controlMain, /min-width: 0;/);
  assert.match(controlMain, /flex: 1;/);

  const inlineActions = ruleBody('inlineActions');
  assert.match(inlineActions, /flex: 0 0 auto;/);
  assert.match(inlineActions, /align-items: center;/);
  assert.match(inlineActions, /flex-wrap: nowrap;/);

  const secretButton = ruleBody('secretButton');
  assert.match(secretButton, /height: 28px;/);
  assert.match(secretButton, /min-height: 28px;/);
  assert.match(secretButton, /border: 1px solid var\(--pl-border\);/);
  assert.match(secretButton, /border-radius: var\(--pl-radius-control\);/);
  assert.match(secretButton, /background: var\(--pl-surface\);/);
  assert.match(secretButton, /white-space: nowrap;/);

  assert.match(formSource, /\{secretAction\}\s*\{inlineActions\.map\(renderActionButton\)\}/);
  assert.match(formSource, /\{field\.secret \? renderSecretHint\(field\) : null\}/);
  assert.doesNotMatch(formSource, /styles\.fieldHeaderMeta\}>\{secretAction\}/);
  assert.match(ruleBody('fieldHeaderMeta'), /flex-wrap: wrap;/);
  assert.doesNotMatch(formStyles, /@media \(max-width: 560px\)/);
});
