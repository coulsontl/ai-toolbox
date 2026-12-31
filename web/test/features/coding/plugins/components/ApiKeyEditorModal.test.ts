import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const editorSource = readFileSync(
  new URL(
    '../../../../../features/coding/plugins/components/ApiKeyEditorModal.tsx',
    import.meta.url,
  ),
  'utf8',
);

const readLocale = (locale: string) => JSON.parse(
  readFileSync(
    new URL(`../../../../../i18n/locales/${locale}.json`, import.meta.url),
    'utf8',
  ),
) as { plugins: { apiKeys: { editor: Record<string, string> } } };

test('the footer model summary interpolates the {{models}} placeholder used by every locale', () => {
  assert.match(
    editorSource,
    /t\('plugins\.apiKeys\.editor\.summaryModel',\s*\{\s*models:\s*summaryModelValue\s*\}\)/,
  );
  for (const locale of ['zh-CN', 'en-US']) {
    const template = readLocale(locale).plugins.apiKeys.editor.summaryModel;
    assert.match(template, /\{\{models\}\}/, `${locale}: ${template}`);
    assert.doesNotMatch(template, /\{\{value\}\}/, `${locale}: ${template}`);
  }
});

test('empty model selection is rejected before saving', () => {
  assert.match(
    editorSource,
    /if \(modelScope === 'selected' && normalizedSelectedModels\.length === 0\) \{\s*const messageText = t\('plugins\.apiKeys\.editor\.modelsSelectionRequired'\);\s*setModelSelectionError\(messageText\);\s*setFormError\(messageText\);\s*return;\s*\}/,
  );
});
