import assert from 'node:assert/strict';
import test from 'node:test';

import {
  filterModelPricing,
  formatContextTierThreshold,
  multiplyPriceString,
  normalizeModelPricingContextTiers,
  resolveEffectiveTierPricing,
} from '../../../../../features/coding/gateway/utils/modelPricing.ts';
import type {
  ModelPricing,
  ModelPricingContextTier,
} from '../../../../../services/proxyGatewayApi.ts';

const pricingList: ModelPricing[] = [
  {
    model_id: 'claude-opus-4-7',
    display_name: 'Claude Opus 4.7',
    input_cost_per_million: '5',
    output_cost_per_million: '25',
    cache_read_cost_per_million: '0.50',
    cache_creation_cost_per_million: '6.25',
  },
  {
    model_id: 'gpt-5.2-codex',
    display_name: 'GPT-5.2 Codex',
    input_cost_per_million: '1.25',
    output_cost_per_million: '10',
    cache_read_cost_per_million: '0.125',
    cache_creation_cost_per_million: '0',
  },
  {
    model_id: 'gemini-3-pro',
    display_name: 'Gemini 3 Pro',
    input_cost_per_million: '2',
    output_cost_per_million: '12',
    cache_read_cost_per_million: '0.5',
    cache_creation_cost_per_million: '0',
  },
];

const ids = (keyword: string) => filterModelPricing(pricingList, keyword).map((pricing) => pricing.model_id);

test('matches model ids and display names case-insensitively', () => {
  assert.deepEqual(ids('OPUS'), ['claude-opus-4-7']);
  assert.deepEqual(ids('codex'), ['gpt-5.2-codex']);
  assert.deepEqual(ids('gemini 3'), ['gemini-3-pro']);
});

test('trims the keyword before matching', () => {
  assert.deepEqual(ids('  opus  '), ['claude-opus-4-7']);
});

test('an empty or whitespace keyword returns the original list', () => {
  assert.equal(filterModelPricing(pricingList, ''), pricingList);
  assert.equal(filterModelPricing(pricingList, '   '), pricingList);
});

test('unmatched keywords return an empty list', () => {
  assert.deepEqual(ids('llama'), []);
});

test('a row with an empty display name still matches on its id', () => {
  const unnamed: ModelPricing = { ...pricingList[0], model_id: 'custom-unnamed', display_name: '' };
  assert.deepEqual(filterModelPricing([unnamed], 'custom'), [unnamed]);
});

// Price strings are digits like "25" or "0.50"; searching them would make a
// query match rows that have nothing to do with the model name. "25" appears
// only in claude-opus-4-7's output price, "0.50" only in its cache-read price.
test('price fields are not searchable', () => {
  assert.deepEqual(ids('25'), []);
  assert.deepEqual(ids('0.50'), []);
});

test('formats context tier thresholds with K/M units and separators', () => {
  assert.equal(formatContextTierThreshold(200_000), '>200K');
  assert.equal(formatContextTierThreshold(272_000), '>272K');
  assert.equal(formatContextTierThreshold(1_000_000), '>1M');
  assert.equal(formatContextTierThreshold(1_050_000), '>1.05M');
  assert.equal(formatContextTierThreshold(1_500_000), '>1.5M');
  assert.equal(formatContextTierThreshold(1_500), '>1,500');
  assert.equal(formatContextTierThreshold(272_500), '>272,500');
  assert.equal(formatContextTierThreshold('200000'), '>200K');
  assert.equal(formatContextTierThreshold(' 1000000 '), '>1M');
  assert.equal(formatContextTierThreshold('not-a-number'), '>not-a-number');
});

test('multiplies decimal prices exactly without floating-point tails', () => {
  assert.equal(multiplyPriceString('0.1', '3'), '0.3');
  assert.equal(multiplyPriceString('0.07', '3'), '0.21');
  assert.equal(multiplyPriceString('0.333', '3'), '0.999');
  assert.equal(multiplyPriceString('0.125', '2'), '0.25');
  assert.equal(multiplyPriceString('5', '1.5'), '7.5');
  assert.equal(multiplyPriceString('0.3', '1.5'), '0.45');
  assert.equal(multiplyPriceString('1.25', '0.1'), '0.125');
  assert.equal(multiplyPriceString('10', '2'), '20');
  assert.equal(multiplyPriceString('0.50', '1'), '0.5');
  assert.equal(multiplyPriceString('0', '5'), '0');
  assert.equal(multiplyPriceString(' 2.5 ', ' 1.2 '), '3');
});

test('multiplyPriceString rejects malformed inputs', () => {
  assert.throws(() => multiplyPriceString('', '2'));
  assert.throws(() => multiplyPriceString('-1', '2'));
  assert.throws(() => multiplyPriceString('1', '1e3'));
  assert.throws(() => multiplyPriceString('1.2.3', '2'));
  assert.throws(() => multiplyPriceString('1', '0.5.5'));
});

test('normalizeModelPricingContextTiers returns an empty valid result for no tiers', () => {
  assert.deepEqual(normalizeModelPricingContextTiers([]), {
    valid: true,
    tiers: [],
    errors: [],
  });
});

test('normalizeModelPricingContextTiers trims, omits blanks, and sorts ascending', () => {
  const result = normalizeModelPricingContextTiers([
    {
      over_tokens: ' 272000 ',
      input_cost_per_million: ' 16 ',
      output_cost_per_million: '',
      cache_read_cost_per_million: ' 0.8 ',
      cache_creation_cost_per_million: null,
    },
    {
      over_tokens: 200_000,
      input_cost_per_million: '8',
      output_cost_per_million: '30',
      cache_read_cost_per_million: undefined,
      cache_creation_cost_per_million: '10',
    },
  ]);
  assert.equal(result.valid, true);
  assert.deepEqual(result.errors, []);
  assert.deepEqual(result.tiers, [
    {
      over_tokens: 200_000,
      input_cost_per_million: '8',
      output_cost_per_million: '30',
      cache_creation_cost_per_million: '10',
    },
    {
      over_tokens: 272_000,
      input_cost_per_million: '16',
      cache_read_cost_per_million: '0.8',
    },
  ]);
  assert.equal('output_cost_per_million' in result.tiers[1], false);
  assert.equal('cache_creation_cost_per_million' in result.tiers[1], false);
});

test('normalizeModelPricingContextTiers rejects invalid thresholds', () => {
  for (const overTokens of [0, -1, 1.5, '0', '-5', '12.5', 'abc', '', null, undefined]) {
    const result = normalizeModelPricingContextTiers([
      { over_tokens: overTokens, input_cost_per_million: '2' },
    ]);
    assert.equal(result.valid, false, `expected invalid threshold for ${String(overTokens)}`);
    assert.deepEqual(result.errors, [
      { index: 0, field: 'over_tokens', code: 'invalid_threshold' },
    ]);
  }
});

test('normalizeModelPricingContextTiers reports duplicate thresholds at the later row', () => {
  const result = normalizeModelPricingContextTiers([
    { over_tokens: 200_000, input_cost_per_million: '2' },
    { over_tokens: '200000', output_cost_per_million: '4' },
  ]);
  assert.equal(result.valid, false);
  assert.deepEqual(result.errors, [
    { index: 1, field: 'over_tokens', code: 'duplicate_threshold' },
  ]);
  assert.equal(result.tiers.length, 1);
  assert.equal(result.tiers[0].over_tokens, 200_000);
});

test('normalizeModelPricingContextTiers requires at least one non-empty price', () => {
  const result = normalizeModelPricingContextTiers([
    {
      over_tokens: 200_000,
      input_cost_per_million: '  ',
      output_cost_per_million: '',
      cache_read_cost_per_million: null,
      cache_creation_cost_per_million: undefined,
    },
  ]);
  assert.equal(result.valid, false);
  assert.deepEqual(result.errors, [{ index: 0, field: 'prices', code: 'missing_price' }]);
});

test('normalizeModelPricingContextTiers rejects negative or malformed prices', () => {
  const result = normalizeModelPricingContextTiers([
    {
      over_tokens: 200_000,
      input_cost_per_million: '-1',
      output_cost_per_million: 'abc',
      cache_read_cost_per_million: '0.5',
      cache_creation_cost_per_million: '1.2.3',
    },
  ]);
  assert.equal(result.valid, false);
  assert.deepEqual(result.errors, [
    { index: 0, field: 'input_cost_per_million', code: 'invalid_price' },
    { index: 0, field: 'output_cost_per_million', code: 'invalid_price' },
    { index: 0, field: 'cache_creation_cost_per_million', code: 'invalid_price' },
  ]);
  assert.deepEqual(result.tiers, [
    { over_tokens: 200_000, cache_read_cost_per_million: '0.5' },
  ]);
});

test('normalizeModelPricingContextTiers keeps input indices for row-level errors', () => {
  const result = normalizeModelPricingContextTiers([
    { over_tokens: 300_000, input_cost_per_million: '3' },
    { over_tokens: 'bad', input_cost_per_million: '4' },
    { over_tokens: 100_000, input_cost_per_million: '1' },
  ]);
  assert.equal(result.valid, false);
  assert.deepEqual(result.errors, [
    { index: 1, field: 'over_tokens', code: 'invalid_threshold' },
  ]);
  assert.deepEqual(
    result.tiers.map((tier) => tier.over_tokens),
    [100_000, 300_000],
  );
});

test('resolveEffectiveTierPricing inherits blank fields and flags overrides', () => {
  const base: ModelPricing = {
    model_id: 'claude-opus-4-7',
    display_name: 'Claude Opus 4.7',
    input_cost_per_million: '5',
    output_cost_per_million: '25',
    cache_read_cost_per_million: '0.50',
    cache_creation_cost_per_million: '6.25',
  };
  const tier: ModelPricingContextTier = {
    over_tokens: 200_000,
    input_cost_per_million: ' 10 ',
    output_cost_per_million: '',
    cache_read_cost_per_million: null,
    cache_creation_cost_per_million: '12.5',
  };
  assert.deepEqual(resolveEffectiveTierPricing(base, tier), {
    input: { value: '10', inherited: false },
    output: { value: '25', inherited: true },
    cacheRead: { value: '0.50', inherited: true },
    cacheCreation: { value: '12.5', inherited: false },
  });
});

test('resolveEffectiveTierPricing marks every field inherited when the tier is empty', () => {
  const base: ModelPricing = {
    model_id: 'gpt-5.2-codex',
    display_name: 'GPT-5.2 Codex',
    input_cost_per_million: '1.25',
    output_cost_per_million: '10',
    cache_read_cost_per_million: '0.125',
    cache_creation_cost_per_million: '0',
  };
  assert.deepEqual(resolveEffectiveTierPricing(base, { over_tokens: 512_000 }), {
    input: { value: '1.25', inherited: true },
    output: { value: '10', inherited: true },
    cacheRead: { value: '0.125', inherited: true },
    cacheCreation: { value: '0', inherited: true },
  });
});
