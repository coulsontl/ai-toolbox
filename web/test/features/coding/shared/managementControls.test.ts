/// <reference types="node" />

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const readSource = (relativePath: string) =>
  readFileSync(new URL(relativePath, import.meta.url), 'utf8');

const managementControlsSource = readSource(
  '../../../../features/coding/shared/management/ManagementControls.tsx',
);
const managementControlsStyles = readSource(
  '../../../../features/coding/shared/management/ManagementControls.module.less',
);

const escapeRegExp = (value: string) => value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

function extractCssBlock(source: string, selector: string): string {
  const match = new RegExp(`^${escapeRegExp(selector)}\\s*\\{`, 'm').exec(source);
  assert.ok(match, `Missing CSS block: ${selector}`);
  const blockStart = match.index;
  const braceStart = source.indexOf('{', blockStart);
  let depth = 0;
  for (let index = braceStart; index < source.length; index += 1) {
    if (source[index] === '{') {
      depth += 1;
    } else if (source[index] === '}') {
      depth -= 1;
      if (depth === 0) {
        return source.slice(blockStart, index + 1);
      }
    }
  }
  throw new Error(`Unclosed CSS block: ${selector}`);
}

function sliceBetween(source: string, startMarker: string, endMarker: string): string {
  const startIndex = source.indexOf(startMarker);
  assert.notEqual(startIndex, -1, `Missing source marker: ${startMarker}`);
  const endIndex = source.indexOf(endMarker, startIndex + startMarker.length);
  assert.notEqual(endIndex, -1, `Missing source marker: ${endMarker}`);
  return source.slice(startIndex, endIndex);
}

const managementButtonSource = sliceBetween(
  managementControlsSource,
  'export const ManagementButton',
  'interface ManagementIconButtonProps',
);
const managementIconButtonSource = sliceBetween(
  managementControlsSource,
  'export const ManagementIconButton',
  'interface ManagementSearchInputProps',
);
const managementSearchInputSource = sliceBetween(
  managementControlsSource,
  'export const ManagementSearchInput',
  'export interface ManagementSegmentedOption',
);

test('ManagementButton delegates to AppButton with compact size mapping', () => {
  assert.match(
    managementControlsSource,
    /import \{ AppButton, AppIconButton \} from '@\/components\/common\/AppButton';/,
  );
  assert.match(
    managementControlsSource,
    /import \{ AppSearchInput \} from '@\/components\/common\/AppInput';/,
  );
  assert.match(
    managementControlsSource,
    /interface ManagementButtonProps extends React\.ButtonHTMLAttributes<HTMLButtonElement> \{\s*icon\?: React\.ReactNode;\s*variant\?: ButtonVariant;\s*controlSize\?: ControlSize;\s*\}/,
  );
  assert.match(managementButtonSource, /<AppButton/);
  assert.match(managementButtonSource, /\{\.\.\.buttonProps\}/);
  assert.match(managementButtonSource, /variant=\{variant\}/);
  assert.match(managementButtonSource, /size=\{controlSize === 'compact' \? 'sm' : 'md'\}/);
  assert.match(managementButtonSource, /icon=\{icon\}/);
  assert.match(managementButtonSource, /className=\{className\}/);
});

test('ManagementIconButton delegates to AppIconButton with size mapping and accessible fallback', () => {
  assert.match(
    managementControlsSource,
    /interface ManagementIconButtonProps extends React\.ButtonHTMLAttributes<HTMLButtonElement> \{\s*icon: React\.ReactNode;\s*danger\?: boolean;\s*controlSize\?: ControlSize;\s*\}/,
  );
  assert.match(managementIconButtonSource, /<AppIconButton/);
  assert.match(managementIconButtonSource, /\{\.\.\.buttonProps\}/);
  assert.match(managementIconButtonSource, /icon=\{icon\}/);
  assert.match(managementIconButtonSource, /size=\{controlSize === 'compact' \? 'sm' : 'md'\}/);
  assert.match(managementIconButtonSource, /danger=\{danger\}/);
  assert.match(managementIconButtonSource, /className=\{className\}/);
  assert.match(
    managementIconButtonSource,
    /aria-label=\{buttonProps\['aria-label'\] \|\| buttonProps\.title\}/,
  );
  assert.doesNotMatch(managementIconButtonSource, /<button/);
});

test('ManagementSearchInput delegates to AppSearchInput with default width and aria fallback', () => {
  assert.match(
    managementControlsSource,
    /interface ManagementSearchInputProps \{\s*value: string;\s*placeholder: string;\s*clearLabel: string;\s*onChange: \(value: string\) => void;\s*className\?: string;\s*ariaLabel\?: string;\s*\}/,
  );
  assert.match(managementSearchInputSource, /<AppSearchInput/);
  assert.match(managementSearchInputSource, /value=\{value\}/);
  assert.match(managementSearchInputSource, /placeholder=\{placeholder\}/);
  assert.match(managementSearchInputSource, /clearLabel=\{clearLabel\}/);
  assert.match(managementSearchInputSource, /onChange=\{onChange\}/);
  assert.match(managementSearchInputSource, /ariaLabel=\{ariaLabel \?\? placeholder\}/);
  assert.match(managementSearchInputSource, /styles\.searchControl/);
  assert.match(
    managementSearchInputSource,
    /className=\{\[styles\.searchControl, className \?\? ''\]\.filter\(Boolean\)\.join\(' '\)\}/,
  );

  const searchControlBlock = extractCssBlock(managementControlsStyles, '.searchControl');
  assert.match(searchControlBlock, /width:\s*min\(280px, 100%\);/);
});

test('Management menu styles keep the compact Magpie scale and drop legacy control CSS', () => {
  const triggerBlock = extractCssBlock(managementControlsStyles, '.menuTrigger');
  assert.match(triggerBlock, /width:\s*28px;/);
  assert.match(triggerBlock, /height:\s*28px;/);
  assert.match(triggerBlock, /border-radius:\s*7px;/);

  const compactTriggerBlock = extractCssBlock(managementControlsStyles, '.menuTriggerCompact');
  assert.match(compactTriggerBlock, /width:\s*26px;/);
  assert.match(compactTriggerBlock, /height:\s*26px;/);
  assert.match(compactTriggerBlock, /border-radius:\s*6px;/);

  const menuBlock = extractCssBlock(managementControlsStyles, '.menu');
  assert.match(menuBlock, /border-radius:\s*8px;/);
  assert.match(menuBlock, /box-shadow:\s*0 8px 24px var\(--color-shadow\);/);

  const menuItemBlock = extractCssBlock(managementControlsStyles, '.menuItem');
  assert.match(menuItemBlock, /min-height:\s*28px;/);
  assert.match(menuItemBlock, /font-size:\s*12\.5px;/);
  assert.match(menuItemBlock, /line-height:\s*20px;/);

  const removedClasses = [
    'button',
    'buttonCompact',
    'buttonDefault',
    'buttonSubtle',
    'buttonGhost',
    'buttonPrimary',
    'buttonDanger',
    'iconButton',
    'iconButtonCompact',
    'iconButtonDanger',
    'searchShell',
    'searchShellWithClear',
    'searchInput',
    'searchClearButton',
  ];
  for (const className of removedClasses) {
    assert.doesNotMatch(
      managementControlsStyles,
      new RegExp(`\\.${className}\\b`),
      `Legacy class .${className} should be removed`,
    );
  }

  const reducedMotionBlock = extractCssBlock(
    managementControlsStyles,
    '@media (prefers-reduced-motion: reduce)',
  );
  assert.match(reducedMotionBlock, /\.menuTrigger,/);
  assert.match(reducedMotionBlock, /\.spinner\s*\{/);
});
