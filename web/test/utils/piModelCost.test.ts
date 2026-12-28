/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  buildPiModelCostFromFormValues,
  normalizePiModelCost,
  readPiModelCostFormValues,
} from '../../utils/piModelCost.ts';

test('normalizePiModelCost keeps complete rates untouched', () => {
  assert.deepEqual(
    normalizePiModelCost({
      input: 0.3,
      output: 1.2,
      cacheRead: 0.03,
      cacheWrite: 0.375,
    }),
    {
      input: 0.3,
      output: 1.2,
      cacheRead: 0.03,
      cacheWrite: 0.375,
    },
  );
});

test('normalizePiModelCost fills a missing cacheWrite with 0', () => {
  assert.deepEqual(
    normalizePiModelCost({ input: 0.3, output: 1.2, cacheRead: 0.03 }),
    { input: 0.3, output: 1.2, cacheRead: 0.03, cacheWrite: 0 },
  );
});

test('normalizePiModelCost fills a missing cacheRead with 0', () => {
  assert.deepEqual(
    normalizePiModelCost({ input: 0.3, output: 1.2, cacheWrite: 0.375 }),
    { input: 0.3, output: 1.2, cacheRead: 0, cacheWrite: 0.375 },
  );
});

test('normalizePiModelCost fills every other rate when only input is present', () => {
  assert.deepEqual(
    normalizePiModelCost({ input: 1.5 }),
    { input: 1.5, output: 0, cacheRead: 0, cacheWrite: 0 },
  );
});

test('normalizePiModelCost converts snake_case aliases and drops them', () => {
  const normalized = normalizePiModelCost({
    input: 1,
    output: 2,
    cache_read: 0.5,
    cache_write: 0.25,
  });

  assert.deepEqual(normalized, {
    input: 1,
    output: 2,
    cacheRead: 0.5,
    cacheWrite: 0.25,
  });
  assert.equal('cache_read' in (normalized ?? {}), false);
  assert.equal('cache_write' in (normalized ?? {}), false);
});

test('normalizePiModelCost prefers camelCase over snake_case aliases', () => {
  assert.deepEqual(
    normalizePiModelCost({
      cacheRead: 0.3,
      cache_read: 0.5,
      cacheWrite: 0.4,
      cache_write: 0.6,
    }),
    { input: 0, output: 0, cacheRead: 0.3, cacheWrite: 0.4 },
  );
});

test('normalizePiModelCost preserves extension fields inside cost', () => {
  const tiers = [{ context: 200000, input: 2 }];
  assert.deepEqual(
    normalizePiModelCost({
      input: 1,
      output: 2,
      imageOutput: 3,
      tiers,
    }),
    {
      imageOutput: 3,
      tiers,
      input: 1,
      output: 2,
      cacheRead: 0,
      cacheWrite: 0,
    },
  );
});

test('normalizePiModelCost returns undefined for empty, non-object, or non-finite costs', () => {
  assert.equal(normalizePiModelCost({}), undefined);
  assert.equal(normalizePiModelCost(null), undefined);
  assert.equal(normalizePiModelCost(undefined), undefined);
  assert.equal(normalizePiModelCost('free'), undefined);
  assert.equal(normalizePiModelCost(0), undefined);
  assert.equal(normalizePiModelCost([1, 2]), undefined);
  assert.equal(
    normalizePiModelCost({ input: Number.NaN, output: Number.POSITIVE_INFINITY }),
    undefined,
  );
  assert.equal(
    normalizePiModelCost({ input: '1', output: null, cache_read: '2' }),
    undefined,
  );
});

test('normalizePiModelCost is idempotent', () => {
  const once = normalizePiModelCost({ input: 1.5, cache_write: 0.25, imageOutput: 3 });
  assert.deepEqual(normalizePiModelCost(once), once);
});

test('buildPiModelCostFromFormValues fills unset fields with 0', () => {
  assert.deepEqual(
    buildPiModelCostFromFormValues(undefined, { costInput: 1.5 }),
    { input: 1.5, output: 0, cacheRead: 0, cacheWrite: 0 },
  );
  assert.deepEqual(
    buildPiModelCostFromFormValues(undefined, {
      costInput: 1,
      costOutput: 2,
      costCacheRead: 0.1,
      costCacheWrite: 0.2,
    }),
    { input: 1, output: 2, cacheRead: 0.1, cacheWrite: 0.2 },
  );
});

test('buildPiModelCostFromFormValues returns undefined when all fields are empty', () => {
  assert.equal(buildPiModelCostFromFormValues(undefined, {}), undefined);
  assert.equal(
    buildPiModelCostFromFormValues(
      { input: 1, output: 2, cacheRead: 0.1, cacheWrite: 0.2 },
      {},
    ),
    undefined,
  );
  assert.equal(
    buildPiModelCostFromFormValues(undefined, {
      costInput: Number.NaN,
      costOutput: undefined,
    }),
    undefined,
  );
});

test('buildPiModelCostFromFormValues fills a cleared field with 0 while editing', () => {
  const existingCost = {
    input: 1,
    output: 2,
    cacheRead: 0.1,
    cacheWrite: 0.2,
    imageOutput: 3,
  };
  assert.deepEqual(
    buildPiModelCostFromFormValues(existingCost, {
      costInput: 1,
      costOutput: undefined,
      costCacheRead: 0.1,
      costCacheWrite: 0.2,
    }),
    { imageOutput: 3, input: 1, output: 0, cacheRead: 0.1, cacheWrite: 0.2 },
  );
});

test('buildPiModelCostFromFormValues preserves extension fields and drops base aliases', () => {
  const existingCost = {
    input: 1,
    output: 2,
    cacheRead: 0.1,
    cacheWrite: 0.2,
    cache_read: 9,
    cache_write: 8,
    imageOutput: 3,
    tiers: [{ context: 200000, input: 2 }],
  };
  const tiers = [{ context: 200000, input: 2 }];
  assert.deepEqual(
    buildPiModelCostFromFormValues(existingCost, { costInput: 4 }),
    {
      imageOutput: 3,
      tiers,
      input: 4,
      output: 0,
      cacheRead: 0,
      cacheWrite: 0,
    },
  );
});

test('buildPiModelCostFromFormValues ignores a non-object existing cost', () => {
  assert.deepEqual(
    buildPiModelCostFromFormValues('legacy', { costCacheWrite: 0.5 }),
    { input: 0, output: 0, cacheRead: 0, cacheWrite: 0.5 },
  );
});

test('readPiModelCostFormValues folds snake_case aliases into form fields', () => {
  assert.deepEqual(
    readPiModelCostFormValues({
      input: 1,
      output: 2,
      cache_read: 0.5,
      cache_write: 0.25,
    }),
    {
      costInput: 1,
      costOutput: 2,
      costCacheRead: 0.5,
      costCacheWrite: 0.25,
    },
  );
});

test('readPiModelCostFormValues prefers camelCase and leaves missing fields undefined', () => {
  assert.deepEqual(
    readPiModelCostFormValues({
      cacheRead: 0.3,
      cache_read: 0.5,
      cacheWrite: 0.4,
      cache_write: 0.6,
    }),
    {
      costInput: undefined,
      costOutput: undefined,
      costCacheRead: 0.3,
      costCacheWrite: 0.4,
    },
  );
  assert.deepEqual(readPiModelCostFormValues({ input: 1 }), {
    costInput: 1,
    costOutput: undefined,
    costCacheRead: undefined,
    costCacheWrite: undefined,
  });
  assert.deepEqual(readPiModelCostFormValues(null), {});
  assert.deepEqual(readPiModelCostFormValues('legacy'), {});
  assert.deepEqual(readPiModelCostFormValues([1, 2]), {});
});

test('readPiModelCostFormValues round-trips snake_case through the form builder', () => {
  const existingCost = { input: 1, output: 2, cache_read: 0.5, cache_write: 0.25, imageOutput: 3 };
  const formValues = readPiModelCostFormValues(existingCost);
  assert.deepEqual(buildPiModelCostFromFormValues(existingCost, formValues), {
    imageOutput: 3,
    input: 1,
    output: 2,
    cacheRead: 0.5,
    cacheWrite: 0.25,
  });
});
