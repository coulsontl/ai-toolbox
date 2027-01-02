import test from 'node:test';
import assert from 'node:assert/strict';

import type { PresetModel } from '../../../../../constants/presetModels.ts';
import {
  buildKimiPresetFormValues,
  kimiApiFormatToPresetNpm,
} from '../../../../../features/coding/kimi/utils/kimiCatalogModels.ts';

function preset(overrides: Partial<PresetModel> = {}): PresetModel {
  return {
    id: 'kimi-k3',
    name: 'Kimi K3',
    ...overrides,
  };
}

test('kimiApiFormatToPresetNpm maps the four provider protocols to their SDK group', () => {
  assert.equal(kimiApiFormatToPresetNpm('anthropic_messages'), '@ai-sdk/anthropic');
  assert.equal(kimiApiFormatToPresetNpm('gemini_native'), '@ai-sdk/google');
  assert.equal(kimiApiFormatToPresetNpm('openai_responses'), '@ai-sdk/openai');
  assert.equal(kimiApiFormatToPresetNpm('openai_chat'), '@ai-sdk/openai-compatible');
});

test('kimiApiFormatToPresetNpm returns undefined for absent or unknown formats', () => {
  assert.equal(kimiApiFormatToPresetNpm(undefined), undefined);
  assert.equal(kimiApiFormatToPresetNpm(null), undefined);
  assert.equal(kimiApiFormatToPresetNpm('  '), undefined);
  assert.equal(kimiApiFormatToPresetNpm('bogus_format'), undefined);
});

test('adding from a preset derives the alias key from the provider key', () => {
  const values = buildKimiPresetFormValues(preset({
    contextLimit: 262144,
    outputLimit: 32768,
  }), {
    isEdit: false,
    providerKey: 'moonshotai',
  });

  assert.equal(values.key, 'moonshotai/kimi-k3');
  assert.equal(values.model, 'kimi-k3');
  assert.equal(values.displayName, 'Kimi K3');
  assert.equal(values.maxContextSize, 262144);
  assert.equal(values.maxOutputSize, 32768);
});

test('adding without a provider key uses the bare preset id as key', () => {
  const values = buildKimiPresetFormValues(preset(), {
    isEdit: false,
    providerKey: '',
  });

  assert.equal(values.key, 'kimi-k3');
  assert.equal(values.model, 'kimi-k3');
});

test('displayName falls back to the preset id when the name is empty', () => {
  const values = buildKimiPresetFormValues(preset({ name: '' }), {
    isEdit: false,
    providerKey: 'custom',
  });

  assert.equal(values.displayName, 'kimi-k3');
});

test('editing keeps the row key and model so picking a preset never renames the row', () => {
  const values = buildKimiPresetFormValues(preset(), {
    isEdit: true,
    providerKey: 'custom',
    currentKey: 'custom/my-alias',
    currentModel: 'kimi-k2.6',
  });

  assert.equal(values.key, 'custom/my-alias');
  assert.equal(values.model, 'kimi-k2.6');
  // Everything else still comes from the preset.
  assert.equal(values.displayName, 'Kimi K3');
});

test('editing falls back to the preset id only when the current key or model is blank', () => {
  const blankBoth = buildKimiPresetFormValues(preset(), {
    isEdit: true,
    providerKey: 'custom',
    currentKey: '   ',
    currentModel: '',
  });
  assert.equal(blankBoth.key, 'kimi-k3');
  assert.equal(blankBoth.model, 'kimi-k3');

  const blankModel = buildKimiPresetFormValues(preset(), {
    isEdit: true,
    providerKey: 'custom',
    currentKey: 'custom/my-alias',
    currentModel: '',
  });
  assert.equal(blankModel.key, 'custom/my-alias');
  assert.equal(blankModel.model, 'kimi-k3');
});

test('capabilities follow the catalog projection order', () => {
  const values = buildKimiPresetFormValues(preset({
    modalities: { input: ['text', 'image', 'video', 'audio'], output: ['text'] },
    tool_call: true,
    reasoning: true,
  }), {
    isEdit: false,
    providerKey: 'moonshotai',
  });

  assert.deepEqual(values.capabilities, [
    'image_in',
    'video_in',
    'audio_in',
    'tool_use',
    'thinking',
  ]);
});

test('capabilities only add flags the preset explicitly declares true', () => {
  const values = buildKimiPresetFormValues(preset({
    modalities: { input: ['text'], output: ['text'] },
    tool_call: false,
    reasoning: false,
  }), {
    isEdit: false,
    providerKey: 'moonshotai',
  });

  assert.equal(values.capabilities, undefined);
});

test('variants keys become supportEfforts restricted to Kimi effort levels', () => {
  const values = buildKimiPresetFormValues(preset({
    variants: {
      none: {},
      max: {},
      high: {},
      low: {},
      medium: {},
      minimal: {},
      xhigh: {},
    },
  }), {
    isEdit: false,
    providerKey: 'moonshotai',
  });

  assert.deepEqual(values.supportEfforts, ['low', 'medium', 'high', 'max']);
  // No prior default → prefers `high`.
  assert.equal(values.defaultEffort, 'high');
});

test('defaultEffort stays when the new list still offers it', () => {
  const values = buildKimiPresetFormValues(preset({
    variants: { low: {}, medium: {}, high: {}, max: {} },
  }), {
    isEdit: false,
    providerKey: 'moonshotai',
    currentDefaultEffort: 'medium',
  });

  assert.equal(values.defaultEffort, 'medium');
});

test('a stale defaultEffort moves to high, or to the first level when high is absent', () => {
  const withHigh = buildKimiPresetFormValues(preset({
    variants: { low: {}, high: {} },
  }), {
    isEdit: false,
    providerKey: 'moonshotai',
    currentDefaultEffort: 'max',
  });
  assert.equal(withHigh.defaultEffort, 'high');

  const withoutHigh = buildKimiPresetFormValues(preset({
    variants: { low: {}, medium: {} },
  }), {
    isEdit: false,
    providerKey: 'moonshotai',
    currentDefaultEffort: 'max',
  });
  assert.equal(withoutHigh.defaultEffort, 'low');
});

test('a preset without supported variants leaves supportEfforts and defaultEffort alone', () => {
  const values = buildKimiPresetFormValues(preset({
    variants: { none: {} },
  }), {
    isEdit: false,
    providerKey: 'moonshotai',
    currentDefaultEffort: 'high',
  });

  assert.equal(values.supportEfforts, undefined);
  assert.equal(values.defaultEffort, undefined);
});
