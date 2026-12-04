import assert from 'node:assert/strict';
import test from 'node:test';

import {
  getSkipPrivacyFromMeta,
  mergeSkipPrivacyIntoMeta,
} from '../../../../../features/coding/shared/providerSkipPrivacy/skipPrivacyUtils.ts';
import { mergeBillingConfigIntoMeta } from '../../../../../features/coding/shared/providerBilling/billingConfigUtils.ts';
import {
  mergeCustomHeadersIntoMeta,
  type CustomHeaderEntry,
} from '../../../../../features/coding/shared/providerHeaders/customHeadersUtils.ts';

interface TestProviderMeta {
  providerType?: string;
  costMultiplier?: string;
  customHeaders?: CustomHeaderEntry[];
  skipPrivacy?: boolean;
}

test('getSkipPrivacyFromMeta only accepts a literal true', () => {
  assert.equal(getSkipPrivacyFromMeta(undefined), false);
  assert.equal(getSkipPrivacyFromMeta(null), false);
  assert.equal(getSkipPrivacyFromMeta('meta'), false);
  assert.equal(getSkipPrivacyFromMeta([]), false);
  assert.equal(getSkipPrivacyFromMeta({}), false);
  assert.equal(getSkipPrivacyFromMeta({ skipPrivacy: false }), false);
  assert.equal(getSkipPrivacyFromMeta({ skipPrivacy: 'true' }), false);
  assert.equal(getSkipPrivacyFromMeta({ skipPrivacy: 1 }), false);
  assert.equal(getSkipPrivacyFromMeta({ skipPrivacy: true }), true);
});

test('mergeSkipPrivacyIntoMeta enables without mutating the input', () => {
  const meta = { providerType: 'openai' };
  const merged = mergeSkipPrivacyIntoMeta(meta, true);

  assert.deepEqual(merged, { providerType: 'openai', skipPrivacy: true });
  assert.deepEqual(meta, { providerType: 'openai' });
});

test('mergeSkipPrivacyIntoMeta disables by removing the key and keeping other fields', () => {
  const meta = { providerType: 'openai', skipPrivacy: true, costMultiplier: '1.5' };
  const merged = mergeSkipPrivacyIntoMeta(meta, false);

  assert.deepEqual(merged, { providerType: 'openai', costMultiplier: '1.5' });
  assert.deepEqual(meta, { providerType: 'openai', skipPrivacy: true, costMultiplier: '1.5' });
});

test('mergeSkipPrivacyIntoMeta keeps an absent meta absent when disabled', () => {
  assert.equal(mergeSkipPrivacyIntoMeta(undefined, false), undefined);
  assert.deepEqual(mergeSkipPrivacyIntoMeta(undefined, true), { skipPrivacy: true });
});

test('skipPrivacy survives chaining with billing and custom-header merges', () => {
  const withBilling = mergeBillingConfigIntoMeta<TestProviderMeta>(
    { providerType: 'openai' },
    {
      enabled: true,
      costMultiplier: '2',
      pricingModelSource: 'inherit',
    },
  );
  const withHeaders = mergeCustomHeadersIntoMeta<TestProviderMeta>(withBilling, {
    enabled: true,
    headers: [{ op: 'set', name: 'X-Test', value: 'yes', from: '', to: '' }],
  });
  const merged = mergeSkipPrivacyIntoMeta(withHeaders, true);

  assert.equal(merged?.skipPrivacy, true);
  assert.equal(merged?.providerType, 'openai');
  assert.equal(merged?.costMultiplier, '2');
  assert.deepEqual(merged?.customHeaders, [
    { op: 'set', name: 'X-Test', value: 'yes', from: '', to: '' },
  ]);
});
