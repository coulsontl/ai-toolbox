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

  const nonSwitchStart = formSource.indexOf('const secretToggle');
  const nonSwitchEnd = formSource.indexOf('const statusEntries', nonSwitchStart);
  assert.ok(nonSwitchStart >= 0 && nonSwitchEnd > nonSwitchStart);
  const nonSwitchBranch = formSource.slice(nonSwitchStart, nonSwitchEnd);
  assert.match(
    nonSwitchBranch,
    /<div className=\{styles\.fieldHeader\}>\s*\{renderFieldLabel\(field\)\}\s*<\/div>/,
  );
  assert.match(
    nonSwitchBranch,
    /<div className=\{styles\.fieldControl\}>\s*<div className=\{styles\.controlWithAction\}>\s*<div className=\{styles\.controlMain\}>\{renderControl\(field\)\}<\/div>\s*\{hasControlActions \? \(\s*<div className=\{styles\.inlineActions\}>\s*\{secretToggle\}\s*\{secretAction\}\s*\{inlineActions\.map\(renderActionButton\)\}\s*<\/div>\s*\) : null\}\s*<\/div>\s*\{isTaskSecretField\(field\) \? renderSecretHint\(field\) : null\}\s*<\/div>\s*\{description\}\s*<\/div>/,
  );
  assert.doesNotMatch(
    nonSwitchBranch,
    /\{description\}[\s\S]*?<div className=\{styles\.fieldControl\}>/,
  );
  assert.doesNotMatch(nonSwitchBranch, /styles\.fieldHeaderMeta/);
});

test('switch fields keep the switch on the label header row with description below', () => {
  const switchStart = formSource.indexOf("if (field.type === 'switch')");
  const switchEnd = formSource.indexOf('const secretToggle', switchStart);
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

  assert.match(formSource, /\{secretToggle\}\s*\{secretAction\}\s*\{inlineActions\.map\(renderActionButton\)\}/);
  assert.match(formSource, /\{secretAction\}\s*\{inlineActions\.map\(renderActionButton\)\}/);
  assert.match(formSource, /\{isTaskSecretField\(field\) \? renderSecretHint\(field\) : null\}/);
  assert.doesNotMatch(formSource, /styles\.fieldHeaderMeta\}>\{secretAction\}/);
  assert.match(ruleBody('fieldHeaderMeta'), /flex-wrap: wrap;/);
  assert.doesNotMatch(formStyles, /@media \(max-width: 560px\)/);
});

test('saved secrets default to a display mask with select-all focus instead of an empty placeholder', () => {
  assert.match(
    formSource,
    /import \{[\s\S]*?MASKED_SECRET_DISPLAY,[\s\S]*?\} from '\.\.\/utils\/taskHelpers';/,
  );
  assert.match(formSource, /revealedSecrets\?: Record<string, string>;/);
  assert.match(formSource, /revealingSecretKeys\?: Record<string, boolean>;/);
  assert.match(formSource, /onRevealSecret\?: \(key: string\) => Promise<string \| null> \| void;/);
  assert.match(formSource, /const \[visibleSecrets, setVisibleSecrets\] = React\.useState<Record<string, boolean>>\(\{\}\);/);
  assert.match(formSource, /resolveTaskSecretFieldState\(\{ saved, cleared, touched, draft \}\)/);
  assert.match(formSource, /const showMask = \(saved && !cleared && locked\)\s*\|\| \(!locked && !visible && \(pristineSaved \|\| \(multiline && draft !== ''\)\)\);/);
  assert.match(formSource, /value=\{MASKED_SECRET_DISPLAY\}/);
  assert.match(formSource, /onFocus=\{selectSecretMaskOnFocus\}/);
  assert.match(formSource, /event\.currentTarget\.select\(\);/);
  assert.match(formSource, /resolveMaskedSecretInput\(event\.target\.value\)/);
  assert.match(formSource, /secretResetSignature/);
  assert.match(
    formSource,
    /setVisibleSecrets\(\(current\) => \(Object\.keys\(current\)\.length === 0 \? current : \{\}\)\);/,
  );
  // The legacy Password input (whose eye showed nothing for saved secrets) is gone.
  assert.doesNotMatch(formSource, /<Input\.Password/);
});

test('eye toggle reveals saved secrets on demand and tracks loading and visibility icons', () => {
  assert.match(formSource, /\bEye,/);
  assert.match(formSource, /\bEyeOff,/);
  assert.match(formSource, /\bLoader2,/);
  assert.match(formSource, /const handleToggleSecretVisibility = async \(/);
  assert.match(formSource, /if \(revealingSecretKeys\[key\]\) return;/);
  assert.match(formSource, /const result = await onRevealSecret\(key\);/);
  assert.match(formSource, /setVisibleSecrets\(\(current\) => \(\{ \.\.\.current, \[key\]: true \}\)\);/);
  assert.match(formSource, /setVisibleSecrets\(\(current\) => \(\{ \.\.\.current, \[key\]: false \}\)\);/);
  assert.match(formSource, /t\('plugins\.tasks\.form\.showSecret'\)/);
  assert.match(formSource, /t\('plugins\.tasks\.form\.hideSecret'\)/);
  assert.match(formSource, /t\('plugins\.tasks\.form\.revealingSecret'\)/);
  assert.match(formSource, /<Loader2 size=\{14\} className=\{styles\.secretSpin\} aria-hidden="true" \/>/);
  assert.match(formSource, /<EyeOff size=\{14\} aria-hidden="true" \/>/);
  assert.match(formSource, /<Eye size=\{14\} aria-hidden="true" \/>/);
  assert.match(formSource, /className=\{styles\.secretIconButton\}/);
  assert.match(formSource, /aria-label=\{label\}/);
  assert.match(formSource, /title=\{label\}/);
});

test('multiline textarea secrets mask by default and switch between mask and plaintext textarea', () => {
  assert.match(formSource, /const multiline = field\.type === 'textarea';/);
  assert.match(
    formSource,
    /if \(multiline\) \{\s*return \(\s*<Input\.TextArea\s+value=\{MASKED_SECRET_DISPLAY\}/,
  );
  assert.match(
    formSource,
    /if \(multiline\) \{\s*setVisibleSecrets\(\(current\) => \(\{ \.\.\.current, \[key\]: true \}\)\);\s*\}\s*emitSecretChange\(nextValue\);/,
  );
  assert.match(
    formSource,
    /if \(visible\) \{\s*const plainValue = pristineSaved \? \(revealed \?\? ''\) : draft;\s*if \(multiline\) \{\s*return \(\s*<Input\.TextArea\s+value=\{plainValue\}/,
  );
  assert.match(formSource, /autoSize=\{\{ minRows: 2, maxRows: 6 \}\}/);
});

test('masked input changes strip mask bullets before reaching onSecretChange', () => {
  const maskedStart = formSource.indexOf('const handleMaskedChange');
  const maskedCall = 'emitSecretChange(nextValue);';
  const maskedEnd = formSource.indexOf(maskedCall, maskedStart);
  assert.ok(maskedStart >= 0 && maskedEnd > maskedStart);
  const maskedHandler = formSource.slice(maskedStart, maskedEnd + maskedCall.length);
  assert.match(maskedHandler, /if \(locked\) return;/);
  assert.match(maskedHandler, /const nextValue = resolveMaskedSecretInput\(event\.target\.value\);/);
  assert.match(maskedHandler, /emitSecretChange\(nextValue\);/);
  assert.doesNotMatch(maskedHandler, /onSecretChange\(key, event\.target\.value\)/);
});

test('preview locked saved secrets cannot be revealed', () => {
  assert.match(
    formSource,
    /const renderSecretToggle = \(field: PluginTaskFieldDef\) => \{\s*const key = field\.key;\s*const \{ saved, state \} = secretStateFor\(field\);\s*if \(savedSecretsLocked && saved\) return null;/,
  );
  assert.match(
    formSource,
    /const handleToggleSecretVisibility = async \(\s*field: PluginTaskFieldDef,\s*pristineSaved: boolean,\s*\) => \{\s*const key = field\.key;\s*if \(savedSecretsLocked && savedSecrets\[key\]\) return;/,
  );
  assert.match(formSource, /readOnly=\{locked\}/);
});

test('preview mode still toggles plaintext for unsaved temporary secrets', () => {
  // The toggle handler guard mirrors renderSecretToggle: only saved secrets are
  // locked in preview mode, while freshly typed temporary values stay toggleable.
  assert.match(
    formSource,
    /const renderSecretToggle = \(field: PluginTaskFieldDef\) => \{[\s\S]*?if \(savedSecretsLocked && saved\) return null;/,
  );
  assert.match(
    formSource,
    /if \(savedSecretsLocked && savedSecrets\[key\]\) return;/,
  );
  assert.doesNotMatch(formSource, /if \(savedSecretsLocked\) return;/);
});

test('async reveal results are discarded when the secret was edited, cleared, toggled or reset meanwhile', () => {
  assert.match(
    formSource,
    /const secretOpSeqRef = React\.useRef<Record<string, number>>\(\{\}\);\s*const bumpSecretOpSeq = \(key: string\): number => \{\s*const next = \(secretOpSeqRef\.current\[key\] \?\? 0\) \+ 1;\s*secretOpSeqRef\.current\[key\] = next;\s*return next;\s*\};/,
  );
  // Editing any secret bumps the key's operation version.
  assert.match(
    formSource,
    /const emitSecretChange = \(value: string\) => \{\s*bumpSecretOpSeq\(key\);\s*onSecretChange\(key, value\);\s*\};/,
  );
  assert.equal((formSource.match(/emitSecretChange\(event\.target\.value\)/g) ?? []).length, 4);
  // The clear/undo action bumps the version too.
  assert.match(
    formSource,
    /onClick=\{\(\) => \{\s*bumpSecretOpSeq\(field\.key\);\s*onClearSecretChange\(field\.key, !cleared\);/,
  );
  // Latching a reveal records the version before awaiting and drops stale results.
  assert.match(
    formSource,
    /if \(currentlyVisible\) \{\s*bumpSecretOpSeq\(key\);\s*setVisibleSecrets\(\(current\) => \(\{ \.\.\.current, \[key\]: false \}\)\);\s*return;\s*\}\s*if \(!pristineSaved \|\| revealedKnown\) \{\s*bumpSecretOpSeq\(key\);\s*setVisibleSecrets\(\(current\) => \(\{ \.\.\.current, \[key\]: true \}\)\);\s*return;\s*\}\s*if \(!onRevealSecret\) return;\s*const opSeq = bumpSecretOpSeq\(key\);\s*const result = await onRevealSecret\(key\);\s*if \(secretOpSeqRef\.current\[key\] !== opSeq\) return;/,
  );
  // Switching task/session/reset signature clears every pending version.
  assert.match(
    formSource,
    /React\.useEffect\(\(\) => \{\s*secretOpSeqRef\.current = \{\};\s*setVisibleSecrets\(\(current\) => \(Object\.keys\(current\)\.length === 0 \? current : \{\}\)\);\s*\}, \[secretResetSignature\]\);/,
  );
});

test('cleared saved secrets show an empty control with placeholder, undo action and hint', () => {
  assert.match(
    formSource,
    /if \(clearSecrets\.includes\(field\.key\)\) return t\('plugins\.tasks\.form\.secretClearedPlaceholder'\);/,
  );
  assert.match(
    formSource,
    /const showMask = \(saved && !cleared && locked\)\s*\|\| \(!locked && !visible && \(pristineSaved \|\| \(multiline && draft !== ''\)\)\);/,
  );
  assert.match(
    formSource,
    /if \(!cleared\) return null;\s*return \(\s*<div className=\{styles\.secretRow\}>\s*<span className=\{styles\.secretClearedHint\}>\s*\{t\('plugins\.tasks\.form\.secretClearedHint'\)\}/,
  );
  assert.match(
    formSource,
    /\{cleared\s*\?\s*t\('plugins\.tasks\.form\.undoClearSecret'\)\s*:\s*t\('plugins\.tasks\.form\.clearSecret'\)\}/,
  );
  // Cleared fields render the (empty) draft in both single-line and textarea
  // controls; typing routes through emitSecretChange so editing resumes at once.
  assert.match(
    formSource,
    /<Input\.TextArea\s+value=\{draft\}\s+placeholder=\{secretPlaceholder\(field\)\}[\s\S]*?onChange=\{\(event\) => \{\s*setVisibleSecrets\(\(current\) => \(\{ \.\.\.current, \[key\]: true \}\)\);\s*emitSecretChange\(event\.target\.value\);\s*\}\}/,
  );
  assert.match(
    formSource,
    /<Input\s+type="password"\s+value=\{draft\}\s+placeholder=\{secretPlaceholder\(field\)\}[\s\S]*?onChange=\{\(event\) => emitSecretChange\(event\.target\.value\)\}/,
  );
});

test('secret controls use isTaskSecretField so password fields without secret flags behave identically', () => {
  assert.match(formSource, /const secretToggle = isTaskSecretField\(field\) \? renderSecretToggle\(field\) : null;/);
  assert.match(formSource, /const secretAction = isTaskSecretField\(field\) \? renderSecretAction\(field\) : null;/);
  assert.match(formSource, /\{isTaskSecretField\(field\) \? renderSecretHint\(field\) : null\}/);
  assert.doesNotMatch(formSource, /field\.secret\s*\?/);
});

test('secret toggle and clear buttons share the 28px compact control baseline with token colors', () => {
  const iconButton = ruleBody('secretIconButton');
  assert.match(iconButton, /width: 28px;/);
  assert.match(iconButton, /height: 28px;/);
  assert.match(iconButton, /min-width: 28px;/);
  assert.match(iconButton, /border: 1px solid var\(--pl-border\);/);
  assert.match(iconButton, /border-radius: var\(--pl-radius-control\);/);
  assert.match(iconButton, /background: var\(--pl-surface\);/);
  assert.match(iconButton, /color: var\(--pl-text-secondary\);/);
  assert.match(formStyles, /\.secretSpin\s*\{[\s\S]*?animation:/);
  assert.doesNotMatch(formStyles, /#[0-9a-fA-F]{3,8}\b/);
});
