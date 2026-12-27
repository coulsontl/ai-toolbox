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

test('locked saved secrets reuse the task secret without exposing a clear action', () => {
  assert.match(formSource, /savedSecretsLocked\?: boolean;/);
  assert.match(formSource, /if \(savedSecretsLocked\) \{[\s\S]*?t\('plugins\.tasks\.form\.secretPreviewReuseHint'\)/);
  assert.match(
    formSource,
    /savedSecrets\[field\.key\]\) \{\s*return savedSecretsLocked\s*\?\s*t\('plugins\.tasks\.form\.secretReusePlaceholder'\)\s*:\s*t\('plugins\.tasks\.form\.secretSavedPlaceholder'\);/,
  );
  assert.match(formStyles, /\.secretLockedHint\s*\{/);
});

test('declarative form rows align labels to the top of multi-line controls', () => {
  assert.match(formStyles, /\.fieldRow\s*\{[\s\S]*?align-items: start;/);
  assert.match(formStyles, /\.fieldLabel\s*\{[\s\S]*?padding-top: 6px;/);
});
