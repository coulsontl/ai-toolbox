/// <reference types="node" />

import assert from 'node:assert/strict';
import test from 'node:test';

import { extractCssBlock, readRepoFile } from '../../../helpers/sourceText.ts';

const appSwitchSource = readRepoFile('web/components/common/AppSwitch/index.tsx');
const appSwitchStyles = readRepoFile('web/components/common/AppSwitch/AppSwitch.module.less');
const appButtonSource = readRepoFile('web/components/common/AppButton/index.tsx');
const appButtonStyles = readRepoFile('web/components/common/AppButton/AppButton.module.less');
const appInputSource = readRepoFile('web/components/common/AppInput/index.tsx');
const appInputStyles = readRepoFile('web/components/common/AppInput/AppInput.module.less');

test('AppSwitch exposes accessible switch semantics and controlled interaction', () => {
  assert.match(appSwitchSource, /export interface AppSwitchProps/);
  assert.match(appSwitchSource, /checked\?: boolean;/);
  assert.match(
    appSwitchSource,
    /onChange\?: \(checked: boolean, event: React\.MouseEvent<HTMLButtonElement>\) => void;/,
  );
  assert.match(appSwitchSource, /size\?: AppSwitchSize;/);
  assert.match(appSwitchSource, /export function AppSwitch\(/);
  assert.match(appSwitchSource, /export default AppSwitch;/);

  assert.match(appSwitchSource, /type="button"/);
  assert.match(appSwitchSource, /role="switch"/);
  assert.match(appSwitchSource, /aria-checked=\{checked\}/);
  assert.match(appSwitchSource, /aria-label=\{ariaLabel\}/);
  assert.match(appSwitchSource, /aria-labelledby=\{ariaLabelledBy\}/);
  assert.match(appSwitchSource, /aria-describedby=\{ariaDescribedBy\}/);
  assert.match(appSwitchSource, /disabled=\{disabled \|\| loading\}/);
  assert.match(appSwitchSource, /aria-busy=\{loading \|\| undefined\}/);
  assert.match(appSwitchSource, /onChange\?\.\(!checked, event\);/);
  assert.match(appSwitchSource, /styles\.spinner/);
});

test('AppSwitch styles keep brand-primary active state and a dark neutral loading dot', () => {
  const checkedBlock = extractCssBlock(appSwitchStyles, '.checked');
  assert.match(checkedBlock, /background:\s*var\(--ant-color-primary, var\(--color-primary\)\);/);

  const switchBlock = extractCssBlock(appSwitchStyles, '.switch');
  assert.match(
    switchBlock,
    /outline:\s*2px solid var\(--ant-color-primary, var\(--color-primary\)\);/,
  );

  assert.match(
    appSwitchStyles,
    /:global\(\[data-theme='dark'\]\) \.switch:not\(\.checked\)\s*\{\s*background:\s*color-mix\(in srgb, #ffffff 18%, var\(--color-bg-container\)\);/,
  );

  const disabledBlock = extractCssBlock(appSwitchStyles, '.disabled');
  assert.match(disabledBlock, /opacity:\s*0\.48;/);
  assert.match(disabledBlock, /cursor:\s*not-allowed;/);

  const spinnerBlock = extractCssBlock(appSwitchStyles, '.spinner');
  assert.match(spinnerBlock, /border:\s*1\.5px solid rgba\(28, 28, 33, 0\.22\);/);
  assert.match(spinnerBlock, /border-top-color:\s*rgba\(28, 28, 33, 0\.72\);/);
  assert.doesNotMatch(spinnerBlock, /--color-text-secondary/);

  const reducedMotionBlock = extractCssBlock(
    appSwitchStyles,
    '@media (prefers-reduced-motion: reduce)',
  );
  assert.match(reducedMotionBlock, /transition:\s*none;/);
  assert.match(reducedMotionBlock, /animation:\s*none;/);
});

test('AppButton and AppIconButton expose sizes, variants and accessible defaults', () => {
  assert.match(appButtonSource, /export interface AppButtonProps extends React\.ButtonHTMLAttributes<HTMLButtonElement>/);
  assert.match(appButtonSource, /export interface AppIconButtonProps extends React\.ButtonHTMLAttributes<HTMLButtonElement>/);
  assert.match(
    appButtonSource,
    /export type AppButtonVariant = 'default' \| 'primary' \| 'subtle' \| 'ghost' \| 'danger';/,
  );
  assert.match(appButtonSource, /export type AppButtonSize = 'sm' \| 'md' \| 'lg';/);
  assert.match(appButtonSource, /export const AppButton = React\.forwardRef<HTMLButtonElement, AppButtonProps>/);
  assert.match(appButtonSource, /export const AppIconButton = React\.forwardRef<HTMLButtonElement, AppIconButtonProps>/);
  assert.match(appButtonSource, /export default AppButton;/);
  assert.match(appButtonSource, /icon\?: React\.ReactNode;/);
  assert.match(appButtonSource, /loading\?: boolean;/);
  assert.match(appButtonSource, /block\?: boolean;/);
  assert.match(appButtonSource, /variant\?: 'ghost' \| 'default';/);
  assert.match(appButtonSource, /danger\?: boolean;/);
  assert.match(appButtonSource, /type = 'button'/);
  assert.match(appButtonSource, /disabled=\{disabled \|\| loading\}/);
  assert.match(appButtonSource, /aria-label=\{rest\['aria-label'\] \?\? rest\.title\}/);
  assert.match(appButtonSource, /size === 'sm' \? styles\.iconSm : styles\.iconMd/);
  assert.match(appButtonSource, /variant === 'default' && styles\.iconDefault/);
  assert.match(appButtonSource, /danger && styles\.iconDanger/);
});

test('AppButton styles match the compact Magpie scale and five variants', () => {
  const buttonBlock = extractCssBlock(appButtonStyles, '.button');
  assert.match(buttonBlock, /font-size:\s*12px;/);
  assert.match(buttonBlock, /line-height:\s*20px;/);
  assert.match(buttonBlock, /font-weight:\s*500;/);
  assert.match(buttonBlock, /white-space:\s*nowrap;/);
  assert.match(buttonBlock, /transform:\s*scale\(0\.98\);/);
  assert.match(buttonBlock, /outline:\s*2px solid var\(--ant-color-primary, var\(--color-primary\)\);/);

  const smBlock = extractCssBlock(appButtonStyles, '.sm');
  assert.match(smBlock, /height:\s*26px;/);
  assert.match(smBlock, /padding:\s*0 9px;/);
  assert.match(smBlock, /border-radius:\s*6px;/);
  const mdBlock = extractCssBlock(appButtonStyles, '.md');
  assert.match(mdBlock, /height:\s*28px;/);
  assert.match(mdBlock, /padding:\s*0 11px;/);
  assert.match(mdBlock, /border-radius:\s*7px;/);
  const lgBlock = extractCssBlock(appButtonStyles, '.lg');
  assert.match(lgBlock, /height:\s*30px;/);
  assert.match(lgBlock, /padding:\s*0 13px;/);
  assert.match(lgBlock, /border-radius:\s*7px;/);

  const defaultBlock = extractCssBlock(appButtonStyles, '.default');
  assert.match(defaultBlock, /background:\s*var\(--color-bg-container\);/);
  assert.match(defaultBlock, /border-color:\s*var\(--color-border-control\);/);
  assert.match(defaultBlock, /box-shadow:\s*0 1px 1px rgba\(0, 0, 0, 0\.04\);/);
  assert.match(
    appButtonStyles,
    /:global\(\[data-theme='dark'\]\) \.default\s*\{\s*box-shadow:\s*none;/,
  );

  const primaryBlock = extractCssBlock(appButtonStyles, '.primary');
  assert.match(primaryBlock, /border-color:\s*var\(--color-primary-btn(?:,|\))/);
  assert.match(primaryBlock, /background:\s*var\(--color-primary-btn(?:,|\))/);
  assert.match(primaryBlock, /color:\s*#ffffff;/);
  assert.match(primaryBlock, /var\(--color-primary-btn-hover/);
  assert.match(primaryBlock, /var\(--color-primary-btn-active/);
  assert.doesNotMatch(primaryBlock, /var\(--ant-color-primary,/);
  assert.doesNotMatch(primaryBlock, /#1668dc|#1554ad|#15417e/);
  assert.doesNotMatch(appButtonStyles, /:global\(\[data-theme='dark'\]\) \.primary\b/);

  const subtleBlock = extractCssBlock(appButtonStyles, '.subtle');
  assert.match(subtleBlock, /background:\s*var\(--color-bg-elevated\);/);

  const ghostBlock = extractCssBlock(appButtonStyles, '.ghost');
  assert.match(ghostBlock, /background:\s*transparent;/);
  assert.match(ghostBlock, /background:\s*var\(--color-bg-hover\);/);

  const dangerBlock = extractCssBlock(appButtonStyles, '.danger');
  assert.match(dangerBlock, /color:\s*var\(--color-status-error\);/);
  assert.match(dangerBlock, /background:\s*var\(--color-status-error-bg\);/);

  const iconSmBlock = extractCssBlock(appButtonStyles, '.iconSm');
  assert.match(iconSmBlock, /width:\s*26px;/);
  assert.match(iconSmBlock, /height:\s*26px;/);
  const iconMdBlock = extractCssBlock(appButtonStyles, '.iconMd');
  assert.match(iconMdBlock, /width:\s*28px;/);
  assert.match(iconMdBlock, /height:\s*28px;/);
  assert.match(
    appButtonStyles,
    /:global\(\[data-theme='dark'\]\) \.iconDefault\s*\{\s*box-shadow:\s*none;/,
  );

  const reducedMotionBlock = extractCssBlock(
    appButtonStyles,
    '@media (prefers-reduced-motion: reduce)',
  );
  assert.match(reducedMotionBlock, /transition:\s*none;/);
  assert.match(reducedMotionBlock, /transform:\s*none;/);
  assert.match(reducedMotionBlock, /animation:\s*none;/);
});

test('AppInput exposes controlled/uncontrolled input with clear and invalid states', () => {
  assert.match(appInputSource, /export interface AppInputProps/);
  assert.match(appInputSource, /export interface AppSearchInputProps/);
  assert.match(appInputSource, /export const AppInput = React\.forwardRef<HTMLInputElement, AppInputProps>/);
  assert.match(appInputSource, /export function AppSearchInput\(/);
  assert.match(appInputSource, /export default AppInput;/);
  assert.match(appInputSource, /size\?: AppInputSize;/);
  assert.match(appInputSource, /prefix\?: React\.ReactNode;/);
  assert.match(appInputSource, /suffix\?: React\.ReactNode;/);
  assert.match(appInputSource, /allowClear\?: boolean;/);
  assert.match(appInputSource, /clearLabel\?: string;/);
  assert.match(appInputSource, /onClear\?: \(\) => void;/);
  assert.match(appInputSource, /invalid\?: boolean;/);
  assert.match(appInputSource, /block\?: boolean;/);
  assert.match(appInputSource, /value,\s*defaultValue,/);
  assert.match(appInputSource, /aria-label=\{clearLabel \?\? 'Clear'\}/);
  assert.match(appInputSource, /Object\.getOwnPropertyDescriptor\(/);
  assert.match(appInputSource, /input\.dispatchEvent\(new Event\('input', \{ bubbles: true \}\)\);/);
  assert.match(appInputSource, /aria-invalid=\{invalid \|\| undefined\}/);
});

test('AppInput styles use compact heights, focus ring and invalid state', () => {
  const fieldBlock = extractCssBlock(appInputStyles, '.field');
  assert.match(fieldBlock, /border:\s*1px solid var\(--color-border-control\);/);
  assert.match(fieldBlock, /border-radius:\s*7px;/);
  assert.match(
    fieldBlock,
    /border-color:\s*var\(--ant-color-primary, var\(--color-primary\)\);/,
  );
  assert.match(
    fieldBlock,
    /box-shadow:\s*0 0 0 2px color-mix\(in srgb, var\(--ant-color-primary, var\(--color-primary\)\) 16%, transparent\);/,
  );

  const smBlock = extractCssBlock(appInputStyles, '.sm');
  assert.match(smBlock, /height:\s*26px;/);
  assert.match(smBlock, /font-size:\s*12px;/);
  const mdBlock = extractCssBlock(appInputStyles, '.md');
  assert.match(mdBlock, /height:\s*28px;/);
  assert.match(mdBlock, /font-size:\s*12\.5px;/);

  const invalidBlock = extractCssBlock(appInputStyles, '.invalid');
  assert.match(invalidBlock, /border-color:\s*var\(--color-status-error\);/);
  assert.match(
    invalidBlock,
    /box-shadow:\s*0 0 0 2px color-mix\(in srgb, var\(--color-status-error\) 16%, transparent\);/,
  );

  const clearButtonBlock = extractCssBlock(appInputStyles, '.clearButton');
  assert.match(clearButtonBlock, /width:\s*16px;/);
  assert.match(clearButtonBlock, /height:\s*16px;/);

  const reducedMotionBlock = extractCssBlock(
    appInputStyles,
    '@media (prefers-reduced-motion: reduce)',
  );
  assert.match(reducedMotionBlock, /transition:\s*none;/);
});

test('AppSearchInput ships a search icon, clear action and IME composition guard', () => {
  assert.match(appInputSource, /<Search size=\{14\} aria-hidden="true" \/>/);
  assert.match(appInputSource, /allowClear/);
  assert.match(appInputSource, /size = 'sm'/);
  assert.match(appInputSource, /const composingRef = React\.useRef\(false\);/);
  assert.match(appInputSource, /onCompositionStart=\{handleCompositionStart\}/);
  assert.match(appInputSource, /onCompositionEnd=\{handleCompositionEnd\}/);
  assert.match(appInputSource, /if \(composingRef\.current\) \{\s*setMirroredValue\(nextValue\);\s*return;\s*\}/);
  assert.match(appInputSource, /const handleCompositionEnd = \(event: React\.CompositionEvent<HTMLInputElement>\) => \{\s*composingRef\.current = false;\s*const nextValue = event\.currentTarget\.value;/);
  assert.match(appInputSource, /placeholder=\{placeholder\}/);
  assert.match(appInputSource, /aria-label=\{ariaLabel\}/);
  assert.match(appInputSource, /disabled=\{disabled\}/);
  assert.match(appInputSource, /className=\{className\}/);
  assert.match(appInputSource, /style=\{style\}/);
});

test('AppSearchInput forwards onKeyDown, clears on Escape and dedupes committed composition changes', () => {
  assert.match(appInputSource, /onKeyDown\?: React\.KeyboardEventHandler<HTMLInputElement>;/);
  assert.match(appInputSource, /const lastEmittedRef = React\.useRef\(value\);/);
  assert.match(appInputSource, /const \[mirroredValue, setMirroredValue\] = React\.useState<string \| null>\(null\);/);
  assert.match(
    appInputSource,
    /React\.useEffect\(\(\) => \{\s*if \(!composingRef\.current\) \{\s*lastEmittedRef\.current = value;\s*\}\s*\}, \[value\]\);/,
  );
  assert.match(
    appInputSource,
    /const emitChange = \(nextValue: string\) => \{\s*if \(nextValue === lastEmittedRef\.current\) \{\s*return;\s*\}/,
  );
  assert.match(appInputSource, /setMirroredValue\(null\);\s*emitChange\(nextValue\);/);
  assert.match(
    appInputSource,
    /const handleKeyDown = \(event: React\.KeyboardEvent<HTMLInputElement>\) => \{\s*onKeyDown\?\.\(event\);\s*if \(event\.defaultPrevented\) \{\s*return;\s*\}\s*if \(event\.key !== 'Escape' \|\| displayedValue\.length === 0\) \{\s*return;\s*\}\s*event\.preventDefault\(\);\s*event\.stopPropagation\(\);/,
  );
  assert.match(appInputSource, /setMirroredValue\(null\);\s*lastEmittedRef\.current = '';\s*onChange\(''\);/);
  assert.match(appInputSource, /onKeyDown=\{handleKeyDown\}/);
});
