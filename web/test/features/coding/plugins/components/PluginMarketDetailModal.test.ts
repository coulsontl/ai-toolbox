import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const modalSource = readFileSync(
  new URL('../../../../../features/coding/plugins/components/PluginMarketDetailModal.tsx', import.meta.url),
  'utf8',
);
const modalStyles = readFileSync(
  new URL('../../../../../features/coding/plugins/components/PluginMarketDetailModal.module.less', import.meta.url),
  'utf8',
);

const blockFor = (source: string, selector: string): string => {
  const start = source.indexOf(`${selector} {`);
  assert.notEqual(start, -1, `${selector} block should exist`);
  const openBrace = source.indexOf('{', start);
  let depth = 0;
  for (let index = openBrace; index < source.length; index += 1) {
    if (source[index] === '{') depth += 1;
    if (source[index] === '}') {
      depth -= 1;
      if (depth === 0) return source.slice(openBrace + 1, index);
    }
  }
  throw new Error(`unterminated ${selector} block`);
};

test('install command copy uses App message context, shared clipboard helper and common toast keys', () => {
  assert.match(modalSource, /import \{[^}]*\bApp\b[^}]*\} from '@\/ui';/);
  assert.doesNotMatch(modalSource, /import \{[^}]*\bmessage\b[^}]*\} from '@\/ui';/);
  assert.match(modalSource, /import \{[^}]*\bCopy\b[^}]*\} from 'lucide-react';/);
  assert.match(modalSource, /import \{ copyTextToClipboard \} from '@\/services\/clipboardApi';/);

  const translationIndex = modalSource.indexOf('const { t, i18n } = useTranslation();');
  const appMessageIndex = modalSource.indexOf('const { message } = App.useApp();');
  const earlyReturnIndex = modalSource.indexOf('if (!listing) {');
  assert.notEqual(translationIndex, -1, 'useTranslation should be called');
  assert.notEqual(appMessageIndex, -1, 'message should come from App.useApp()');
  assert.notEqual(earlyReturnIndex, -1, 'listing early return should exist');
  assert.ok(translationIndex < appMessageIndex, 'App.useApp() should follow useTranslation()');
  assert.ok(appMessageIndex < earlyReturnIndex, 'App.useApp() should run before the listing early return');

  const handlerStart = modalSource.indexOf('const handleCopyInstallCommand = async () => {');
  assert.notEqual(handlerStart, -1, 'copy handler should exist');
  const handlerEnd = modalSource.indexOf('\n  };', handlerStart);
  assert.notEqual(handlerEnd, -1, 'copy handler should be terminated');
  const handlerBlock = modalSource.slice(handlerStart, handlerEnd);
  assert.match(handlerBlock, /if \(!installCommand\) return;/);
  assert.match(handlerBlock, /try \{/);
  assert.match(handlerBlock, /await copyTextToClipboard\(installCommand\);/);
  assert.match(handlerBlock, /message\.success\(t\('common\.copied'\)\);/);
  assert.match(handlerBlock, /catch \{/);
  assert.match(handlerBlock, /message\.error\(t\('common\.copyFailed'\)\);/);
});

test('install command row renders the full command with an accessible copy button only when present', () => {
  const installCommandBranch = /\{installCommand \? \(([\s\S]*?)\) : null\}/.exec(modalSource)?.[1] ?? '';
  assert.notEqual(
    installCommandBranch,
    '',
    'install command UI should be inside the installCommand conditional branch',
  );
  assert.match(installCommandBranch, /styles\.installCommandRow/);

  const codeElementMatch = /<code\b([^>]*)>([\s\S]*?)<\/code>/.exec(installCommandBranch);
  const codeAttributes = codeElementMatch?.[1] ?? '';
  const codeContent = codeElementMatch?.[2] ?? '';
  assert.match(codeAttributes, /styles\.installCommandCode/);
  assert.match(codeAttributes, /title=\{installCommand\}/);
  assert.match(codeContent, /\{installCommand\}/);

  assert.match(installCommandBranch, /<Tooltip title=\{t\('common\.copy'\)\}>\s*<button\b/);
  assert.match(installCommandBranch, /type="button"/);
  assert.match(installCommandBranch, /styles\.installCommandCopy/);
  assert.match(installCommandBranch, /aria-label=\{t\('common\.copy'\)\}/);
  assert.match(installCommandBranch, /onClick=\{\(\) => void handleCopyInstallCommand\(\)\}/);
  assert.match(installCommandBranch, /<Copy\b[^>]*\bsize=\{14\}[^>]*\baria-hidden="true"/);
  assert.match(installCommandBranch, /<\/button>\s*<\/Tooltip>/);
});

test('install command copy styles keep the row shrinking-safe and use plugin theme tokens', () => {
  const rowBlock = blockFor(modalStyles, '.installCommandRow');
  assert.match(rowBlock, /display:\s*flex;/);
  assert.match(rowBlock, /flex:\s*1 1 auto;/);
  assert.doesNotMatch(rowBlock, /flex:\s*1 1 100%/);
  assert.match(rowBlock, /min-width:\s*0;/);
  assert.match(rowBlock, /align-items:\s*center;/);
  assert.match(rowBlock, /gap:\s*6px;/);

  const codeBlock = blockFor(modalStyles, '.installCommandCode');
  assert.match(codeBlock, /flex:\s*1 1 auto;/);
  assert.match(codeBlock, /min-width:\s*0;/);
  assert.match(codeBlock, /overflow:\s*hidden;/);
  assert.match(codeBlock, /text-overflow:\s*ellipsis;/);
  assert.match(codeBlock, /white-space:\s*nowrap;/);

  const copyBlock = blockFor(modalStyles, '.installCommandCopy');
  assert.match(copyBlock, /width:\s*30px;/);
  assert.match(copyBlock, /height:\s*30px;/);
  assert.match(copyBlock, /flex:\s*0 0 auto;/);
  assert.match(copyBlock, /background:\s*var\(--pl-surface\);/);
  assert.match(copyBlock, /border:\s*1px solid var\(--pl-border\);/);
  assert.match(copyBlock, /border-radius:\s*var\(--pl-radius-control\);/);
  assert.match(copyBlock, /color:\s*var\(--pl-text-secondary\);/);
  assert.match(copyBlock, /cursor:\s*pointer;/);
  assert.match(copyBlock, /150ms var\(--pl-ease\)/);

  const hoverBlock = blockFor(copyBlock, '&:hover');
  assert.match(hoverBlock, /border-color:\s*var\(--pl-border-strong\);/);
  assert.match(hoverBlock, /background:\s*var\(--pl-surface-hover\);/);
  assert.match(hoverBlock, /color:\s*var\(--pl-text-primary\);/);

  const focusBlock = blockFor(copyBlock, '&:focus-visible');
  assert.match(focusBlock, /outline:\s*2px solid var\(--pl-accent-border\);/);
  assert.match(focusBlock, /outline-offset:\s*2px;/);

  assert.doesNotMatch(copyBlock, /#[0-9a-fA-F]{3,8}\b|rgba?\(/);
});

test('copy button disables transitions under reduced motion', () => {
  const reducedMotionBlock = blockFor(modalStyles, '@media (prefers-reduced-motion: reduce)');
  assert.match(reducedMotionBlock, /\.installCommandCopy,/);
  assert.match(reducedMotionBlock, /transition:\s*none;/);
});
