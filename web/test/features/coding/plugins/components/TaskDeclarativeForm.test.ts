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
    /<div className=\{styles\.fieldHeader\}>[\s\S]*?<div className=\{styles\.fieldControl\}>[\s\S]*?\{field\.secret \? renderSecretHint\(field\) : null\}\s*<\/div>\s*\{description\}\s*<\/div>/,
  );
  assert.doesNotMatch(
    nonSwitchBranch,
    /\{description\}[\s\S]*?<div className=\{styles\.fieldControl\}>/,
  );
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

test('saved secret clear action sits in the field header while long hints stay under the control', () => {
  assert.match(
    formSource,
    /\{secretAction \? \(\s*<div className=\{styles\.fieldHeaderMeta\}>\{secretAction\}<\/div>\s*\) : null\}/,
  );
  assert.match(formSource, /\{field\.secret \? renderSecretHint\(field\) : null\}/);
  assert.match(ruleBody('fieldHeaderMeta'), /flex-wrap: wrap;/);
});
