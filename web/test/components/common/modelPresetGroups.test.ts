/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import { buildModelPresetGroups } from '../../../components/common/modelPresetGroups.ts';
import type { PresetModel } from '../../../constants/presetModels.ts';

const preset = (id: string, name = id): PresetModel => ({ id, name });

const catalog: Record<string, PresetModel[]> = {
  '@ai-sdk/openai': [
    preset('gpt-5', 'GPT-5'),
    preset('shared-model', 'Shared OpenAI'),
  ],
  '@ai-sdk/anthropic': [
    preset('shared-model', 'Shared Anthropic'),
    preset('claude-4', 'Claude 4'),
  ],
  xai: [
    preset('grok-4', 'Grok 4'),
    preset('shared-model', 'Shared xAI'),
  ],
};

const ids = (presets: PresetModel[]) => presets.map((item) => item.id);

test('single primary npm type splits primary/other groups and dedupes by id across groups', () => {
  const result = buildModelPresetGroups(catalog, '@ai-sdk/openai');

  assert.deepEqual(ids(result.primaryPresets), ['gpt-5', 'shared-model']);
  assert.equal(result.primaryPresets[1].name, 'Shared OpenAI');
  assert.deepEqual(ids(result.otherPresets), ['claude-4', 'grok-4']);
  assert.equal(result.preferredNpm, '@ai-sdk/openai');
  assert.equal(result.hasAny, true);

  // Surrounding whitespace and duplicate entries normalize to the same group.
  const normalized = buildModelPresetGroups(catalog, [
    ' @ai-sdk/openai ',
    '@ai-sdk/openai',
    '   ',
  ]);
  assert.deepEqual(ids(normalized.primaryPresets), ['gpt-5', 'shared-model']);
  assert.deepEqual(ids(normalized.otherPresets), ['claude-4', 'grok-4']);
  assert.equal(normalized.preferredNpm, '@ai-sdk/openai');
});

test('multiple primary npm types keep their declared order (xAI first, protocol SDK after)', () => {
  const result = buildModelPresetGroups(catalog, ['xai', '@ai-sdk/openai']);

  // xAI is collected first, so its `shared-model` wins the global dedupe.
  assert.deepEqual(ids(result.primaryPresets), ['grok-4', 'shared-model', 'gpt-5']);
  assert.equal(result.primaryPresets[1].name, 'Shared xAI');
  assert.deepEqual(ids(result.otherPresets), ['claude-4']);
  assert.equal(result.preferredNpm, 'xai');
  assert.equal(result.hasAny, true);

  const reversed = buildModelPresetGroups(catalog, ['@ai-sdk/openai', 'xai']);
  assert.deepEqual(ids(reversed.primaryPresets), ['gpt-5', 'shared-model', 'grok-4']);
  assert.deepEqual(ids(reversed.otherPresets), ['claude-4']);
  assert.equal(reversed.preferredNpm, '@ai-sdk/openai');
});

test('missing, empty or unknown primary npm types fall back to the full deduped catalog', () => {
  const expectedAll = ['gpt-5', 'shared-model', 'claude-4', 'grok-4'];

  for (const primaryNpmTypes of [undefined, [], '', '  ', ['  ']] as const) {
    const result = buildModelPresetGroups(catalog, primaryNpmTypes);
    assert.deepEqual(ids(result.primaryPresets), expectedAll);
    assert.deepEqual(result.otherPresets, []);
    assert.equal(result.preferredNpm, undefined);
    assert.equal(result.hasAny, true);
  }

  const unknown = buildModelPresetGroups(catalog, 'unknown-sdk');
  assert.deepEqual(ids(unknown.primaryPresets), expectedAll);
  assert.deepEqual(unknown.otherPresets, []);
  assert.equal(unknown.preferredNpm, 'unknown-sdk');
  assert.equal(unknown.hasAny, true);

  // A declared group that exists but holds no presets also triggers the fallback.
  const emptyGroup = buildModelPresetGroups(
    { ...catalog, '@ai-sdk/empty': [] },
    '@ai-sdk/empty',
  );
  assert.deepEqual(ids(emptyGroup.primaryPresets), expectedAll);
  assert.deepEqual(emptyGroup.otherPresets, []);
  assert.equal(emptyGroup.preferredNpm, '@ai-sdk/empty');
  assert.equal(emptyGroup.hasAny, true);
});

test('skips empty ids and reports hasAny false for an empty catalog', () => {
  const blankIds = buildModelPresetGroups(
    {
      '@ai-sdk/openai': [
        preset('', 'Empty'),
        preset('   ', 'Blank'),
        preset('  gpt-5  ', 'Padded GPT-5'),
        preset('gpt-5', 'Duplicate GPT-5'),
      ],
    },
    '@ai-sdk/openai',
  );
  assert.deepEqual(ids(blankIds.primaryPresets), ['  gpt-5  ']);
  assert.deepEqual(blankIds.otherPresets, []);
  assert.equal(blankIds.preferredNpm, '@ai-sdk/openai');
  assert.equal(blankIds.hasAny, true);

  const onlyBlankIds = buildModelPresetGroups(
    { '@ai-sdk/openai': [preset('', 'Empty'), preset('   ', 'Blank')] },
    '@ai-sdk/openai',
  );
  assert.deepEqual(onlyBlankIds.primaryPresets, []);
  assert.deepEqual(onlyBlankIds.otherPresets, []);
  assert.equal(onlyBlankIds.hasAny, false);

  const emptyCatalog = buildModelPresetGroups({}, '@ai-sdk/openai');
  assert.deepEqual(emptyCatalog.primaryPresets, []);
  assert.deepEqual(emptyCatalog.otherPresets, []);
  assert.equal(emptyCatalog.preferredNpm, '@ai-sdk/openai');
  assert.equal(emptyCatalog.hasAny, false);

  const noPrimaryEmptyCatalog = buildModelPresetGroups({});
  assert.deepEqual(noPrimaryEmptyCatalog.primaryPresets, []);
  assert.deepEqual(noPrimaryEmptyCatalog.otherPresets, []);
  assert.equal(noPrimaryEmptyCatalog.preferredNpm, undefined);
  assert.equal(noPrimaryEmptyCatalog.hasAny, false);
});
