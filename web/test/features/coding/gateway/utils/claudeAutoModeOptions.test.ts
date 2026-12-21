import assert from 'node:assert/strict';
import test from 'node:test';

import {
  CLAUDE_SAFEGUARDS_MODEL_MAX_LEN,
  CLAUDE_SAFEGUARDS_TIMEOUT_DEFAULT,
  CLAUDE_SAFEGUARDS_TIMEOUT_MAX,
  CLAUDE_SAFEGUARDS_TIMEOUT_MIN,
  buildClaudeSafeguardsModelGroups,
  parseClaudeSafeguardsTimeout,
  validateClaudeSafeguardsModel,
  type ClaudeSafeguardsModelGroup,
} from '../../../../../features/coding/gateway/utils/claudeAutoModeOptions.ts';

const groupByKey = (
  groups: ClaudeSafeguardsModelGroup[],
  key: ClaudeSafeguardsModelGroup['key'],
) => groups.find((group) => group.key === key)?.options ?? [];

test('constants mirror the backend safeguard contract', () => {
  assert.equal(CLAUDE_SAFEGUARDS_MODEL_MAX_LEN, 256);
  assert.equal(CLAUDE_SAFEGUARDS_TIMEOUT_MIN, 5);
  assert.equal(CLAUDE_SAFEGUARDS_TIMEOUT_MAX, 120);
  assert.equal(CLAUDE_SAFEGUARDS_TIMEOUT_DEFAULT, 20);
});

test('empty or missing sources degrade to four empty groups', () => {
  const groups = buildClaudeSafeguardsModelGroups();
  assert.deepEqual(groups.map((group) => group.key), [
    'modelRoutes',
    'pluginProviders',
    'customChannels',
    'claudeProviders',
  ]);
  for (const group of groups) {
    assert.deepEqual(group.options, []);
  }
});

test('partial sources fill only the provided group', () => {
  const groups = buildClaudeSafeguardsModelGroups({
    customChannels: [
      { id: 'custom-1', name: 'Only Channel', enabled: true, models: [{ id: 'm1', name: 'M1' }] },
    ],
  });
  assert.deepEqual(groupByKey(groups, 'modelRoutes'), []);
  assert.deepEqual(groupByKey(groups, 'pluginProviders'), []);
  assert.deepEqual(groupByKey(groups, 'claudeProviders'), []);
  assert.deepEqual(groupByKey(groups, 'customChannels'), [
    { value: 'custom-1/m1', label: 'Only Channel / M1' },
  ]);
});

test('model routes filter disabled entries, dedupe values, show display names and sort stably', () => {
  const groups = buildClaudeSafeguardsModelGroups({
    modelRoutes: [
      { modelId: 'zeta-guard', displayName: 'Zeta Guard', enabled: true },
      { modelId: 'haiku-guard', displayName: '', enabled: true },
      { modelId: 'haiku-guard', displayName: 'Duplicate label', enabled: true },
      { modelId: 'same-name', displayName: 'same-name', enabled: true },
      { modelId: 'disabled-guard', displayName: 'Disabled Guard', enabled: false },
      { modelId: '   ', displayName: 'Blank', enabled: true },
    ],
  });

  assert.deepEqual(groupByKey(groups, 'modelRoutes'), [
    { value: 'haiku-guard', label: 'haiku-guard' },
    { value: 'same-name', label: 'same-name' },
    { value: 'zeta-guard', label: 'zeta-guard · Zeta Guard' },
  ]);
});

test('plugin providers filter errored channels and build provider/model values and labels', () => {
  const groups = buildClaudeSafeguardsModelGroups({
    pluginProviders: [
      {
        id: 'provider-b',
        name: 'Beta Channel',
        models: [
          { id: 'model-2', name: 'Model Two' },
          { id: 'model-1', name: '' },
          { id: 'model-2', name: 'Model Two Duplicate' },
          { id: '   ', name: 'Blank Model' },
        ],
        listError: '',
      },
      {
        id: 'provider-a',
        name: '',
        models: [{ id: 'm1', name: 'M1' }],
      },
      {
        id: 'provider-err',
        name: 'Broken Channel',
        models: [{ id: 'm1', name: 'M1' }],
        listError: 'fetch failed',
      },
      {
        id: 'provider-empty',
        name: 'Empty Channel',
        models: [],
      },
    ],
  });

  assert.deepEqual(groupByKey(groups, 'pluginProviders'), [
    { value: 'provider-b/model-2', label: 'Beta Channel / Model Two' },
    { value: 'provider-b/model-1', label: 'Beta Channel / model-1' },
    { value: 'provider-a/m1', label: 'provider-a / M1' },
  ]);
});

test('custom channels keep only enabled channels with model values and labels', () => {
  const groups = buildClaudeSafeguardsModelGroups({
    customChannels: [
      {
        id: 'custom-2',
        name: 'Custom Two',
        enabled: true,
        models: [
          { id: 'claude-haiku-4-5', name: 'Haiku' },
          { id: 'claude-haiku-4-5', name: 'Haiku Duplicate' },
        ],
      },
      {
        id: 'custom-1',
        name: '',
        enabled: true,
        models: [{ id: 'gpt-x', name: '' }],
      },
      {
        id: 'custom-off',
        name: 'Disabled Channel',
        enabled: false,
        models: [{ id: 'blocked-model', name: 'Blocked' }],
      },
      {
        id: 'custom-empty',
        name: 'Empty Channel',
        enabled: true,
        models: [],
      },
    ],
  });

  assert.deepEqual(groupByKey(groups, 'customChannels'), [
    { value: 'custom-2/claude-haiku-4-5', label: 'Custom Two / Haiku' },
    { value: 'custom-1/gpt-x', label: 'custom-1 / gpt-x' },
  ]);
});

test('Claude providers strip [1M]/[1m], skip official and disabled providers, dedupe and drop legacy reasoning', () => {
  const groups = buildClaudeSafeguardsModelGroups({
    claudeProviders: [
      {
        category: 'third_party',
        isDisabled: false,
        settingsConfig: JSON.stringify({
          env: {
            ANTHROPIC_MODEL: 'claude-sonnet-5',
            ANTHROPIC_DEFAULT_HAIKU_MODEL: 'claude-haiku-4-5[1M]',
            ANTHROPIC_DEFAULT_SONNET_MODEL: 'claude-sonnet-5[1m]',
            ANTHROPIC_DEFAULT_OPUS_MODEL: 'claude-opus-5',
            ANTHROPIC_DEFAULT_FABLE_MODEL: 'claude-fable-5',
            CLAUDE_CODE_SUBAGENT_MODEL: 'claude-haiku-4-5',
            ANTHROPIC_CUSTOM_MODEL_OPTION: '  custom-model  ',
            ANTHROPIC_REASONING_MODEL: 'legacy-reasoning',
          },
        }),
      },
      {
        category: 'custom',
        isDisabled: false,
        settingsConfig: JSON.stringify({
          model: 'legacy-default',
          haikuModel: 'claude-haiku-4-5[1M]',
          opusModel: 'claude-opus-5',
        }),
      },
      {
        category: 'official',
        isDisabled: false,
        settingsConfig: JSON.stringify({
          env: { ANTHROPIC_MODEL: 'official-model' },
        }),
      },
      {
        category: 'third_party',
        isDisabled: true,
        settingsConfig: JSON.stringify({
          env: { ANTHROPIC_MODEL: 'disabled-model' },
        }),
      },
      {
        category: 'third_party',
        settingsConfig: '',
      },
    ],
  });

  assert.deepEqual(groupByKey(groups, 'claudeProviders'), [
    { value: 'claude-fable-5', label: 'claude-fable-5' },
    { value: 'claude-haiku-4-5', label: 'claude-haiku-4-5' },
    { value: 'claude-opus-5', label: 'claude-opus-5' },
    { value: 'claude-sonnet-5', label: 'claude-sonnet-5' },
    { value: 'custom-model', label: 'custom-model' },
    { value: 'legacy-default', label: 'legacy-default' },
  ]);
});

test('duplicate values across groups stay only in the highest-priority group', () => {
  const groups = buildClaudeSafeguardsModelGroups({
    modelRoutes: [
      { modelId: 'qwen4-35b-a3b', displayName: 'Qwen4 35B', enabled: true },
    ],
    pluginProviders: [
      {
        id: 'shared-channel',
        name: 'Plugin Channel',
        models: [{ id: 'm1', name: 'M1' }],
      },
    ],
    customChannels: [
      {
        id: 'shared-channel',
        name: 'Custom Channel',
        enabled: true,
        models: [{ id: 'm1', name: 'M1' }],
      },
    ],
    claudeProviders: [
      {
        category: 'third_party',
        isDisabled: false,
        settingsConfig: JSON.stringify({
          env: {
            ANTHROPIC_MODEL: 'qwen4-35b-a3b',
            ANTHROPIC_DEFAULT_HAIKU_MODEL: 'qwen4-35b-a3b',
            ANTHROPIC_DEFAULT_SONNET_MODEL: 'claude-sonnet-5',
          },
        }),
      },
    ],
  });

  // Bare model names resolve to model routes before Claude provider models.
  assert.deepEqual(groupByKey(groups, 'modelRoutes'), [
    { value: 'qwen4-35b-a3b', label: 'qwen4-35b-a3b · Qwen4 35B' },
  ]);
  // A channel/model value resolves to plugin providers before custom channels.
  assert.deepEqual(groupByKey(groups, 'pluginProviders'), [
    { value: 'shared-channel/m1', label: 'Plugin Channel / M1' },
  ]);
  assert.deepEqual(groupByKey(groups, 'customChannels'), []);
  assert.deepEqual(groupByKey(groups, 'claudeProviders'), [
    { value: 'claude-sonnet-5', label: 'claude-sonnet-5' },
  ]);

  const allValues = groups.flatMap((group) => group.options.map((option) => option.value));
  assert.equal(new Set(allValues).size, allValues.length);
});

test('validateClaudeSafeguardsModel enforces trimmed length and control characters', () => {
  assert.equal(validateClaudeSafeguardsModel(''), null);
  assert.equal(validateClaudeSafeguardsModel('   '), null);
  assert.equal(validateClaudeSafeguardsModel('claude-haiku-4-5'), null);
  assert.equal(validateClaudeSafeguardsModel('a'.repeat(256)), null);
  assert.equal(validateClaudeSafeguardsModel('a'.repeat(257)), 'tooLong');
  assert.equal(validateClaudeSafeguardsModel(`  ${'a'.repeat(256)}  `), null);
  // Rust counts characters (code points), not UTF-16 code units.
  assert.equal(validateClaudeSafeguardsModel('模'.repeat(256)), null);
  assert.equal(validateClaudeSafeguardsModel('模'.repeat(257)), 'tooLong');
  assert.equal(validateClaudeSafeguardsModel('model\u0007name'), 'controlChar');
  assert.equal(validateClaudeSafeguardsModel('line\nbreak'), 'controlChar');
  assert.equal(validateClaudeSafeguardsModel(`${'a'.repeat(257)}\u0007`), 'tooLong');
});

test('parseClaudeSafeguardsTimeout accepts 5..=120 integers and falls back on invalid input', () => {
  assert.equal(parseClaudeSafeguardsTimeout('45', 20), 45);
  assert.equal(parseClaudeSafeguardsTimeout(' 45 ', 20), 45);
  assert.equal(parseClaudeSafeguardsTimeout('5', 20), 5);
  assert.equal(parseClaudeSafeguardsTimeout('120', 20), 120);

  // Numeric values are clamped into the accepted range.
  assert.equal(parseClaudeSafeguardsTimeout('4', 20), 5);
  assert.equal(parseClaudeSafeguardsTimeout('121', 20), 120);
  assert.equal(parseClaudeSafeguardsTimeout('0', 20), 5);

  // Empty or non-integer input restores the (clamped) fallback.
  assert.equal(parseClaudeSafeguardsTimeout('', 30), 30);
  assert.equal(parseClaudeSafeguardsTimeout('   ', 30), 30);
  assert.equal(parseClaudeSafeguardsTimeout('abc', 30), 30);
  assert.equal(parseClaudeSafeguardsTimeout('12.5', 30), 30);
  assert.equal(parseClaudeSafeguardsTimeout('-5', 30), 30);
  assert.equal(parseClaudeSafeguardsTimeout('1e2', 30), 30);
  assert.equal(parseClaudeSafeguardsTimeout('99999999999999999999', 30), 30);

  // A corrupt fallback is clamped too, and NaN falls back to the default.
  assert.equal(parseClaudeSafeguardsTimeout('', 0), 5);
  assert.equal(parseClaudeSafeguardsTimeout('', 999), 120);
  assert.equal(parseClaudeSafeguardsTimeout('', Number.NaN), 20);
});
